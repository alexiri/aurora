//! docs/18 §GitLab connector, SEC-176: `credentials.validate`, the daily expiry check, the
//! rotation and its write-back, and a dead token. The token never appears anywhere but in
//! GitLab's requests and the write-back.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

mod support;

use std::time::Duration;

use aurora_conformance_connector::gitlab_platform::Rotation;
use aurora_connector_gitlab::integ::Settings;
use aurora_connector_sdk::Connector;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use support::*;

/// An expiry check with the first poll, then none for a long time.
fn checking(s: &mut Settings) {
    s.check_on_start = true;
    s.dead_grace = Duration::from_millis(100);
    s.writeback_backoff = (Duration::from_millis(30), Duration::from_millis(60));
    s.refused_retry = Duration::from_millis(400);
}

/// A token that expires in ten days: due under the default 30.
fn due() -> Options {
    Options {
        expires_in: Some(10),
        tune: checking,
        ..Options::default()
    }
}

fn rotations(t: &T) -> usize {
    t.gl.state()
        .requests
        .iter()
        .filter(|(m, p, _)| m == "POST" && p.ends_with("/self/rotate"))
        .count()
}

async fn token_report(t: &T) -> TokenReport {
    t.wait("a token report", || {
        t.h.core
            .presence_reports()
            .into_iter()
            .find_map(|r| r.token)
    })
    .await
}

/// The token the connector uses now.
fn current(t: &T) -> String {
    t.account().unwrap().token().expose().to_owned()
}

fn works(t: &T, token: &str) -> bool {
    t.gl.state().tokens.get(token).is_some_and(|k| k.active)
}

#[tokio::test]
async fn a_token_far_from_expiry_is_reported_and_kept() {
    let t = start(
        Options {
            expires_in: Some(200),
            tune: checking,
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let report = token_report(&t).await;
    assert_eq!(report.renewal, TokenRenewal::Automatic);
    assert_eq!(report.reason, None);
    assert_eq!(report.expires_at.as_deref(), Some("2027-06-16T00:00:00Z"));
    assert_eq!(rotations(&t), 0);
    t.finish().await;
}

#[tokio::test]
async fn a_due_token_is_rotated_with_an_expiry_and_stored() {
    let t = start(due(), |_| {}).await;
    t.wait("the write-back", || {
        (!t.h.core.credential_writes().is_empty()).then_some(())
    })
    .await;
    let write = t.h.core.credential_writes().remove(0);
    assert_eq!(write.target.connection_id, Some(t.connection));
    assert_eq!(write.expected_version, 1);
    assert_eq!(write.expires_at.as_deref(), Some("2027-11-28T00:00:00Z"));
    let new = write.credentials["token"].as_str().unwrap().to_owned();
    assert_ne!(new, t.token);
    assert!(!works(&t, &t.token), "GitLab made the old token inactive");
    t.wait("the new token in use", || {
        (current(&t) == new).then_some(())
    })
    .await;
    t.settle().await;
    assert!(t.h.core.events().is_empty(), "no dead token");
    assert_eq!(rotations(&t), 1);
    t.finish().await;
}

#[tokio::test]
async fn a_lifetime_over_the_servers_maximum_takes_the_maximum() {
    let t = start(
        Options {
            config: json!({"server_url": "https://tracker.test", "token_lifetime_days": 900}),
            ..due()
        },
        |gl| gl.state().max_lifetime_days = Some(100),
    )
    .await;
    t.wait("the write-back", || {
        (!t.h.core.credential_writes().is_empty()).then_some(())
    })
    .await;
    assert_eq!(
        t.h.core.credential_writes()[0].expires_at.as_deref(),
        Some("2027-03-08T00:00:00Z")
    );
    assert_eq!(rotations(&t), 2);
    t.finish().await;
}

#[tokio::test]
async fn the_write_back_is_retried_until_stored_and_the_new_token_used_meanwhile() {
    let t = start_failing(503, "credential_check_failed", 12).await;
    t.wait("retries", || {
        (t.h.core.credential_attempts().len() >= 4).then_some(())
    })
    .await;
    assert!(t.h.core.credential_writes().is_empty());
    let new = current(&t);
    assert_ne!(new, t.token);
    assert!(works(&t, &new));
    // The new token reads the to-do list while it is not stored.
    t.gl.state().comment(ISSUE, ANN, "@nm still here?");
    t.settle().await;
    assert_eq!(t.events().len(), 1);
    t.wait("stored in the end", || {
        (!t.h.core.credential_writes().is_empty()).then_some(())
    })
    .await;
    assert_eq!(
        t.h.core.credential_writes()[0].credentials["token"],
        json!(new)
    );
    assert!(works(&t, &new), "the new token is never revoked");
    t.finish().await;
}

/// A due token whose first `times` write-backs the core answers with `status`.
async fn start_failing(status: u16, code: &'static str, times: u32) -> T {
    let t = start(
        Options {
            // The check runs a little later than the start, once the failures are set.
            tune: |s| {
                checking(s);
                s.check_on_start = false;
                s.rotation_every = Duration::from_millis(700);
                s.poll_override = Some(Duration::from_millis(100));
            },
            ..due()
        },
        |_| {},
    )
    .await;
    t.h.core.fail_next_credential_writes(status, code, times);
    t
}

#[tokio::test]
async fn a_conflict_revokes_only_the_connectors_own_token_and_takes_the_persons() {
    let t = start_failing(409, "stale_version", 1).await;
    t.wait("the refused write-back", || {
        (!t.h.core.credential_attempts().is_empty()).then_some(())
    })
    .await;
    let made = t.h.core.credential_attempts()[0].credentials["token"]
        .as_str()
        .unwrap()
        .to_owned();
    // Nothing is revoked before the configuration shows what is stored.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(works(&t, &made));
    // A person's token arrives with its own version.
    let persons = {
        let mut st = t.gl.state();
        st.new_token(NM, &["api"], Some("2027-10-01".into()))
    };
    t.h.core.add_presence(presence_of(
        t.presence,
        t.integration,
        t.connection,
        &persons,
        2,
    ));
    t.wait("the made token revoked", || {
        (!works(&t, &made)).then_some(())
    })
    .await;
    assert!(works(&t, &persons));
    assert_eq!(current(&t), persons);
    let revokes =
        t.gl.state()
            .requests
            .iter()
            .filter(|(m, p, _)| m == "DELETE" && p.ends_with("/self"))
            .count();
    assert_eq!(revokes, 1);
    t.finish().await;
}

#[tokio::test]
async fn a_lost_answer_followed_by_a_conflict_never_revokes_the_stored_token() {
    let t = start_failing(409, "stale_version", 1_000).await;
    t.wait("the refused write-back", || {
        (!t.h.core.credential_attempts().is_empty()).then_some(())
    })
    .await;
    let made = t.h.core.credential_attempts()[0].credentials["token"]
        .as_str()
        .unwrap()
        .to_owned();
    // The first attempt was stored after all: the configuration serves the new token.
    t.h.core.add_presence(presence_of(
        t.presence,
        t.integration,
        t.connection,
        &made,
        2,
    ));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(works(&t, &made), "revoking it would strand the agent");
    assert_eq!(current(&t), made);
    t.finish().await;
}

#[tokio::test]
async fn a_refused_write_back_keeps_the_token_and_asks_for_a_new_one_once() {
    let t = start_failing(422, "presence_account_mismatch", 3).await;
    let asked = t
        .wait("the unsaved report", || {
            t.h.core
                .presence_reports()
                .into_iter()
                .filter_map(|r| r.token)
                .find(|r| r.reason == Some(TokenRenewalReason::UnsavedRotation))
        })
        .await;
    assert_eq!(asked.renewal, TokenRenewal::Manual);
    // The expiry of the token that was stored, never an invented date: ten days on.
    assert_eq!(asked.expires_at.as_deref(), Some("2026-12-08T00:00:00Z"));
    let made = current(&t);
    assert!(works(&t, &made));
    // A rename back lets a later retry through; the report was made once.
    t.wait("stored in the end", || {
        (!t.h.core.credential_writes().is_empty()).then_some(())
    })
    .await;
    assert_eq!(t.h.core.credential_attempts().len(), 4);
    let unsaved =
        t.h.core
            .presence_reports()
            .into_iter()
            .filter_map(|r| r.token)
            .filter(|r| r.reason == Some(TokenRenewalReason::UnsavedRotation))
            .count();
    assert_eq!(unsaved, 1);
    assert_eq!(rotations(&t), 1, "nothing is rotated while one is unsaved");
    assert!(works(&t, &made));
    t.finish().await;
}

/// The rotated token is the only working one: losing the integration's lease while it is not yet
/// stored keeps it, and the write-back goes on after the integration is open again.
#[tokio::test]
async fn a_lost_lease_during_the_write_back_keeps_the_new_token() {
    let t = start_failing(503, "credential_check_failed", 1_000).await;
    t.wait("retries", || {
        (t.h.core.credential_attempts().len() >= 2).then_some(())
    })
    .await;
    let made = current(&t);
    assert_ne!(made, t.token);
    t.lose_lease().await;
    t.h.core.fail_next_credential_writes(503, "", 0);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The core still serves the old token, which GitLab no longer takes.
    t.reopen(&t.token, 1);
    t.wait("stored after the reopen", || {
        (!t.h.core.credential_writes().is_empty()).then_some(())
    })
    .await;
    assert_eq!(
        t.h.core.credential_writes()[0].credentials["token"],
        json!(made)
    );
    assert!(works(&t, &made));
    t.wait("the new token in use", || {
        t.account()
            .map(|a| a.token().expose() == made)?
            .then_some(())
    })
    .await;
    t.gl.state().comment(ISSUE, ANN, "@nm after the move");
    t.settle().await;
    let events = t.events();
    assert_eq!(events.len(), 1, "no dead token: {events:?}");
    assert_eq!(rotations(&t), 1);
    t.finish().await;
}

/// The same while GitLab has not answered the rotation yet: it has already made the old token
/// inactive, so the answer must still be taken.
#[tokio::test]
async fn a_lost_lease_during_the_rotation_still_takes_its_answer() {
    let t = start(
        Options {
            tune: |s| {
                checking(s);
                s.check_on_start = false;
                s.rotation_every = Duration::from_millis(500);
                s.poll_override = Some(Duration::from_millis(100));
            },
            ..due()
        },
        |_| {},
    )
    .await;
    t.gl.state().rotate_delay = Some(Duration::from_millis(900));
    t.wait("the rotation under way", || {
        (rotations(&t) == 1).then_some(())
    })
    .await;
    t.lose_lease().await;
    // Open again before GitLab answers.
    t.reopen(&t.token, 1);
    t.wait("stored", || {
        (!t.h.core.credential_writes().is_empty()).then_some(())
    })
    .await;
    let made = t.h.core.credential_writes()[0].credentials["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(works(&t, &made));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(t.events().is_empty(), "no dead token: {:?}", t.events());
    assert_eq!(rotations(&t), 1);
    t.finish().await;
}

#[tokio::test]
async fn a_renamed_account_is_not_rotated() {
    let t = start(due(), |gl| {
        gl.state().users.get_mut(&NM).unwrap().username = "renamed".into();
    })
    .await;
    let report = token_report(&t).await;
    assert_eq!(report.renewal, TokenRenewal::Manual);
    assert_eq!(report.reason, Some(TokenRenewalReason::Failed));
    assert_eq!(report.expires_at.as_deref(), Some("2026-12-08T00:00:00Z"));
    assert_eq!(rotations(&t), 0);
    assert!(works(&t, &t.token));
    t.finish().await;
}

#[tokio::test]
async fn where_rotation_cannot_work_a_person_is_told_why() {
    for (rotation, scopes, expires_in, reason) in [
        (Rotation::Missing, vec!["api"], Some(10), "not_supported"),
        (Rotation::Forbidden, vec!["api"], Some(10), "refused"),
        (Rotation::Works, vec!["read_api"], Some(10), "missing_scope"),
        (Rotation::Works, vec!["api"], None, "no_expiry"),
    ] {
        let t = start(
            Options {
                scopes,
                expires_in,
                tune: checking,
                ..Options::default()
            },
            |gl| gl.state().rotation = rotation,
        )
        .await;
        let report = token_report(&t).await;
        assert_eq!(report.renewal, TokenRenewal::Manual, "{reason}");
        assert_eq!(
            report.reason.as_ref().map(TokenRenewalReason::as_str),
            Some(reason)
        );
        assert_eq!(report.expires_at.is_none(), expires_in.is_none());
        assert!(t.h.core.credential_attempts().is_empty());
        assert!(works(&t, &t.token));
        t.finish().await;
    }
}

#[tokio::test]
async fn a_token_that_stays_refused_removes_the_presence_once() {
    let t = start(
        Options {
            tune: |s| {
                s.dead_grace = Duration::from_millis(100);
                s.poll_override = Some(Duration::from_millis(100));
            },
            ..Options::default()
        },
        |_| {},
    )
    .await;
    // A rotation whose write-back was lost with the host: the stored token is inactive.
    t.gl.state().tokens.get_mut(&t.token).unwrap().active = false;
    let events = t
        .wait("presence.removed", || {
            let e = t.events();
            (!e.is_empty()).then_some(e)
        })
        .await;
    let Ok(EventPayload::PresenceRemoved(removed)) = events[0].parse() else {
        panic!("{events:?}");
    };
    assert_eq!(removed.presence_id, Some(t.presence));
    assert_eq!(removed.reason, PresenceRemovedReason::TokenRevoked);
    assert_eq!(removed.bot_ref, NM.to_string());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(t.events().len(), 1);
    let polls = t.gl.state().polls();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        t.gl.state().polls(),
        polls,
        "a dead token is not polled with"
    );
    // A person's new token is polled with again.
    let persons = t.gl.state().new_token(NM, &["api"], None);
    t.h.core.add_presence(presence_of(
        t.presence,
        t.integration,
        t.connection,
        &persons,
        2,
    ));
    t.wait("polls again", || {
        (t.gl.state().polls() > polls).then_some(())
    })
    .await;
    t.finish().await;
}

const SUDO_REFUSED: &str =
    "This token can act as other GitLab users (sudo scope). Create one without it.";

/// (FIX-339) A token with the `sudo` scope is refused when it is checked, whatever else it has.
#[tokio::test]
async fn validate_refuses_a_token_that_can_act_as_other_users() {
    let t = start(Options::default(), |_| {}).await;
    let sudo = t.gl.state().new_token(NM, &["api", "sudo"], None);
    for mode in [None, Some("probe".to_owned())] {
        let e = t
            .connector
            .validate(CredentialsValidateOp {
                config: json!({"server_url": "https://tracker.test"}),
                credentials: json!({"token": sudo}),
                mode,
                choices_query: Default::default(),
            })
            .await
            .unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (ErrorCode::Invalid, SUDO_REFUSED)
        );
    }
    t.finish().await;
}

/// (FIX-339) A stored token with the `sudo` scope is not used: nothing is read or posted with
/// it, and the core is told once, so the presence needs attention.
#[tokio::test]
async fn a_served_token_that_can_act_as_other_users_is_not_used() {
    let t = start(
        Options {
            tune: |s| s.poll_override = Some(Duration::from_millis(100)),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let sudo = t.gl.state().new_token(NM, &["api", "sudo"], None);
    t.h.core.add_presence(presence_of(
        t.presence,
        t.integration,
        t.connection,
        &sudo,
        2,
    ));
    t.wait("the new token served", || {
        (current(&t) == sudo).then_some(())
    })
    .await;
    // A reply queued for the presence is not sent with it.
    let r = t.op("message.post", t.post("Issue:501", json!({}))).await;
    assert_ne!(r.outcome, Outcome::Ok, "{r:?}");
    assert!(t.notes(ISSUE).is_empty(), "{:?}", t.notes(ISSUE));
    let events = t
        .wait("presence.removed", || {
            let e = t.events();
            (!e.is_empty()).then_some(e)
        })
        .await;
    let Ok(EventPayload::PresenceRemoved(removed)) = events[0].parse() else {
        panic!("{events:?}");
    };
    assert_eq!(removed.presence_id, Some(t.presence));
    assert_eq!(removed.reason, PresenceRemovedReason::AccountTooPowerful);
    let polls = t.gl.state().polls();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(t.gl.state().polls(), polls, "nothing is polled with it");
    assert_eq!(t.events().len(), 1);
    // A token without the scope is used again.
    let fine = t.gl.state().new_token(NM, &["api"], None);
    t.h.core.add_presence(presence_of(
        t.presence,
        t.integration,
        t.connection,
        &fine,
        3,
    ));
    t.wait("polls again", || {
        (t.gl.state().polls() > polls).then_some(())
    })
    .await;
    t.finish().await;
}

/// (FIX-339) A token whose record lists no scopes says nothing about what it may do: it is not
/// used, and nothing is concluded about it until its record can be read.
#[tokio::test]
async fn a_served_token_whose_scopes_cannot_be_read_is_not_used() {
    let t = start(
        Options {
            tune: |s| s.poll_override = Some(Duration::from_millis(100)),
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let unreadable = [
        json!({"active": true}),
        json!({"scopes": null, "active": true}),
        json!({"scopes": "api", "active": true}),
    ];
    let mut served = String::new();
    for (answer, version) in unreadable.into_iter().zip(2u64..) {
        let token = {
            let mut st = t.gl.state();
            st.token_self = Some(answer.clone());
            st.new_token(NM, &["api"], None)
        };
        t.h.core.add_presence(presence_of(
            t.presence,
            t.integration,
            t.connection,
            &token,
            version,
        ));
        t.wait("the new token served", || {
            (current(&t) == token).then_some(())
        })
        .await;
        let r = t.op("message.post", t.post("Issue:501", json!({}))).await;
        assert_ne!(r.outcome, Outcome::Ok, "{answer}: {r:?}");
        // A poll that was under way with the token before is over by now.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let polls = t.gl.state().polls();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(t.gl.state().polls(), polls, "{answer}: polled with it");
        served = token;
    }
    assert!(t.notes(ISSUE).is_empty(), "{:?}", t.notes(ISSUE));
    assert!(t.events().is_empty(), "{:?}", t.events());
    // Once the record reads, the same token is used.
    let polls = t.gl.state().polls();
    t.gl.state().token_self = None;
    t.wait("polls again", || {
        (t.gl.state().polls() > polls).then_some(())
    })
    .await;
    assert_eq!(current(&t), served);
    t.finish().await;
}

#[tokio::test]
async fn a_token_replaced_in_time_is_never_reported_dead() {
    let t = start(
        Options {
            tune: |s| {
                s.dead_grace = Duration::from_millis(800);
                s.poll_override = Some(Duration::from_millis(100));
            },
            ..Options::default()
        },
        |_| {},
    )
    .await;
    let persons = {
        let mut st = t.gl.state();
        st.tokens.get_mut(&t.token).unwrap().active = false;
        st.new_token(NM, &["api"], None)
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    t.h.core.add_presence(presence_of(
        t.presence,
        t.integration,
        t.connection,
        &persons,
        2,
    ));
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(t.events().is_empty(), "{:?}", t.events());
    t.finish().await;
}

#[tokio::test]
async fn validate_reads_the_server_and_the_account() {
    let t = start(Options::default(), |_| {}).await;
    let validate = |credentials: Value, mode: Option<&str>| {
        let c = t.connector.clone();
        let op = CredentialsValidateOp {
            config: json!({"server_url": "HTTPS://Tracker.test/"}),
            credentials,
            mode: mode.map(str::to_owned),
            choices_query: Default::default(),
        };
        async move { c.validate(op).await }
    };
    // The integration: no token, the version endpoint (401 is GitLab answering).
    let server = validate(json!({}), None).await.unwrap();
    assert_eq!(server["tenant_ref"], "https://tracker.test");
    assert_eq!(server["tenant_label"], "tracker.test");
    assert!(server.get("presence").is_none());
    for mode in [None, Some("probe")] {
        let before = t.gl.state().requests.len();
        let account = validate(json!({"token": t.token}), mode).await.unwrap();
        assert_eq!(
            account["presence"],
            json!({"platform_user_ref": "101", "handle": "@nm", "display_name": "NM Tester",
                   "token_expires_at": "2027-06-16T00:00:00Z"})
        );
        // Only reads, in probe mode or not.
        assert!(
            t.gl.state().requests[before..]
                .iter()
                .all(|(m, _, _)| m == "GET")
        );
    }
    let read_only = t.gl.state().new_token(NM, &["read_api"], None);
    let e = validate(json!({"token": read_only}), None)
        .await
        .unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (ErrorCode::Invalid, "This token needs the api scope.")
    );
    let e = validate(json!({"token": "glpat-canary-not-a-token"}), None)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::CredentialDead);
    assert!(!e.message.contains("canary"));
    // Nothing the connector prints about itself holds a token.
    let account = t.account().unwrap();
    let shown = format!("{account:?} {:?}", account.token());
    assert!(!shown.contains(&t.token), "{shown}");
    assert!(!format!("{:?}", t.connector.manifest()).contains(&t.token));
    t.finish().await;
}
