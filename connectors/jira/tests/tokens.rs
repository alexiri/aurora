//! docs/27 §The token, §Rotation and the token rows of §Risks: the new token is made first and
//! the old one deleted only after the core stored the new one; whatever Jira or the core
//! refuses, nothing is created twice, no token is left behind unreported, and the agent keeps
//! a working token.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

mod support;

use std::time::Duration;

use aurora_conformance_connector::jira_driver;
use aurora_conformance_connector::jira_platform::TokenRoute;
use aurora_protocol::connector::*;
use serde_json::{Value, json};
use support::*;

/// Days left that are inside the 30-day rotation window.
const NEAR: i64 = 10;

fn near() -> Options {
    Options {
        expires_in: Some(NEAR),
        ..Options::default()
    }
}

fn report(r: &PresenceReport) -> (Option<String>, TokenRenewal, Option<TokenRenewalReason>) {
    let t = r.token.clone().expect("a token report");
    (t.expires_at, t.renewal, t.reason)
}

impl T {
    fn token_reports(&self) -> Vec<PresenceReport> {
        self.h
            .core
            .presence_reports()
            .into_iter()
            .filter(|r| r.token.is_some())
            .collect()
    }

    fn last_report(&self) -> (Option<String>, TokenRenewal, Option<TokenRenewalReason>) {
        report(self.token_reports().last().expect("no report"))
    }

    fn creates(&self) -> usize {
        self.jira.state().count("POST", "/rest/pat/latest/tokens")
    }

    fn deletes(&self) -> usize {
        self.jira
            .state()
            .count("DELETE", "/rest/pat/latest/tokens/")
    }

    fn live(&self, id: u64) -> bool {
        self.jira
            .state()
            .tokens
            .iter()
            .any(|t| t.id == id && t.active)
    }

    /// The token the core holds for the connection.
    fn stored(&self) -> (u64, String) {
        let (version, c) = self
            .h
            .core
            .connection_credentials(self.connection)
            .expect("a stored token");
        (version, c["token"].as_str().unwrap_or_default().to_owned())
    }

    fn made(&self) -> Vec<(u64, String, String)> {
        self.jira
            .state()
            .tokens
            .iter()
            .filter(|t| t.id != self.token_id)
            .map(|t| (t.id, t.value.clone(), t.name.clone()))
            .collect()
    }
}

#[tokio::test]
async fn the_expiry_is_read_and_reported_and_a_far_one_is_not_rotated() {
    let t = start(Options::default(), |_| {}).await;
    t.check().await;
    let (expires, renewal, reason) = t.last_report();
    assert_eq!(expires.as_deref(), Some("2027-06-16T00:00:00Z"));
    assert_eq!((renewal, reason), (TokenRenewal::Automatic, None));
    assert_eq!(t.creates(), 0);
    t.finish().await;
}

#[tokio::test]
async fn a_token_that_never_expires_is_not_rotated() {
    let t = start(
        Options {
            expires_in: None,
            ..Options::default()
        },
        |_| {},
    )
    .await;
    t.check().await;
    assert_eq!(
        t.last_report(),
        (
            None,
            TokenRenewal::Manual,
            Some(TokenRenewalReason::NoExpiry)
        )
    );
    assert_eq!(t.creates(), 0);
    t.finish().await;
}

/// §Risks: the token list and the expiry field. Nothing readable → `manual`/`not_supported`,
/// and nothing is created.
#[tokio::test]
async fn an_expiry_that_cannot_be_read_is_reported_and_nothing_is_created() {
    let cases: [fn(&aurora_conformance_connector::jira_platform::FakeJira); 6] = [
        |j| j.state().list_tokens = TokenRoute::Refused(403),
        |j| j.state().list_tokens = TokenRoute::Refused(404),
        |j| j.state().list_tokens = TokenRoute::Refused(405),
        |j| j.state().list_tokens = TokenRoute::Unreadable,
        // The field is not there, or is called otherwise.
        |j| j.state().tokens[0].expiring_at = None,
        // Several tokens, and none can be told to be the one in use.
        |j| {
            j.state().new_token(NM, "another", Some(5));
        },
    ];
    for (n, seed) in cases.into_iter().enumerate() {
        let t = start(near(), seed).await;
        t.check().await;
        assert_eq!(
            t.last_report(),
            (
                None,
                TokenRenewal::Manual,
                Some(TokenRenewalReason::NotSupported)
            ),
            "case {n}"
        );
        assert_eq!(t.creates(), 0, "case {n}");
        t.finish().await;
    }
}

/// A token is expired from its expiry instant on, by the connector's own clock (here frozen at
/// the start of its "today"): another token that expires at that instant leaves one live token,
/// which is renewed.
#[tokio::test]
async fn a_token_at_its_expiry_instant_is_not_a_live_one() {
    let t = start(near(), |j| {
        j.state().new_token(NM, "another", Some(0));
    })
    .await;
    t.check().await;
    assert_eq!(t.creates(), 1);
    t.finish().await;
}

/// D-494: the new token is made with the current one, written back, and only then is the old
/// one deleted, with the new one.
#[tokio::test]
async fn the_old_token_is_deleted_only_after_the_new_one_is_stored() {
    let t = start(near(), |_| {}).await;
    // The core cannot store anything for a while.
    t.h.core
        .fail_next_credential_writes(503, "credential_check_failed", 4);
    t.check().await;
    t.wait("the write-back is retried", || {
        (t.h.core.credential_attempts().len() >= 3).then_some(())
    })
    .await;
    assert!(t.live(t.token_id), "the old token still works");
    assert_eq!(t.deletes(), 0, "nothing is deleted before the store");
    t.wait("stored", || (t.stored().0 == 2).then_some(())).await;
    t.wait("the old token is gone", || {
        (!t.live(t.token_id)).then_some(())
    })
    .await;
    let made = t.made();
    assert_eq!(made.len(), 1);
    assert_eq!(t.stored().1, made[0].1);
    assert!(t.live(made[0].0));
    assert!(
        made[0].2.starts_with("aurora-")
            && made[0].2.ends_with("-20261128")
            && made[0].2.len() <= 40,
        "{}",
        made[0].2
    );
    let write = t.h.core.credential_writes().pop().unwrap();
    assert_eq!(write.target.connection_id, Some(t.connection));
    assert_eq!(write.expected_version, 1);
    assert_eq!(write.expires_at.as_deref(), Some("2027-11-28T00:00:00Z"));
    // Made with the old token, deleted with the new one.
    let requests = t.jira.state().requests.clone();
    let creators: Vec<Option<String>> = requests
        .iter()
        .filter(|r| r.0 == "POST" && r.1.starts_with("/rest/pat/latest/tokens"))
        .map(|r| r.2.clone())
        .collect();
    assert_eq!(creators, [Some(NM.to_owned())]);
    let deleted: Vec<String> = requests
        .iter()
        .filter(|r| r.0 == "DELETE")
        .map(|r| r.1.clone())
        .collect();
    assert_eq!(deleted, [format!("/rest/pat/latest/tokens/{}", t.token_id)]);
    // The connector goes on with the new one, and the next check finds nothing to do.
    t.check().await;
    assert_eq!(t.creates(), 1);
    assert_eq!(t.last_report().1, TokenRenewal::Automatic);
    t.finish().await;
}

#[tokio::test]
async fn a_lifetime_longer_than_jira_allows_is_asked_again_at_its_maximum_once() {
    let t = start(near(), |j| j.state().max_lifetime_days = Some(90)).await;
    t.check().await;
    t.wait("stored", || (t.stored().0 == 2).then_some(())).await;
    assert_eq!(t.creates(), 2);
    let write = t.h.core.credential_writes().pop().unwrap();
    assert_eq!(write.expires_at.as_deref(), Some("2027-02-26T00:00:00Z"));
    t.finish().await;
}

/// §Risks: token-authenticated creation refused → `manual`/`refused`, nothing changed, and
/// never tried again until a person stores another token.
#[tokio::test]
async fn a_refused_create_changes_nothing_and_is_not_repeated() {
    for status in [400, 401, 403, 404, 405] {
        let t = start(near(), move |j| {
            j.state().create_token = TokenRoute::Refused(status)
        })
        .await;
        t.check().await;
        assert_eq!(
            t.last_report(),
            (
                Some("2026-12-08T00:00:00Z".into()),
                TokenRenewal::Manual,
                Some(TokenRenewalReason::Refused)
            ),
            "{status}"
        );
        t.check().await;
        // Nor after the replica lost and regained the integration.
        t.lose_lease().await;
        t.reopen(&t.token, 1);
        t.wait("served again", || t.account().map(|_| ())).await;
        t.check().await;
        assert_eq!(t.creates(), 1, "{status}");
        assert_eq!(t.deletes(), 0);
        assert!(t.live(t.token_id));
        assert!(t.h.core.credential_attempts().is_empty());
        // A person stores another token: rotation is tried again.
        t.jira.state().create_token = TokenRoute::Works;
        let theirs = {
            let mut st = t.jira.state();
            for token in &mut st.tokens {
                token.active = false;
            }
            st.new_token(NM, "by hand", Some(NEAR)).value
        };
        t.h.core
            .add_connection(t.connection, 2, json!({"token": theirs}));
        t.serve(&theirs, 2);
        t.wait("the person's token", || {
            (t.account()?.version() == 2).then_some(())
        })
        .await;
        t.check().await;
        assert_eq!(t.creates(), 2, "{status}");
        t.finish().await;
    }
}

#[tokio::test]
async fn a_full_token_list_refuses_the_create_and_is_reported() {
    let t = start(near(), |_| {}).await;
    t.jira.state().fail(
        "POST",
        "/rest/pat/latest/tokens",
        403,
        json!({"exception": "com.atlassian.pats.exception.UserTokenLimitExceededException",
            "error": "You can't create more than 10 tokens. Delete one of your existing tokens to create a new one."}),
        1,
    );
    t.check().await;
    assert_eq!(t.last_report().2, Some(TokenRenewalReason::Refused));
    t.finish().await;
}

/// A success nobody can read: never repeated, and the token Jira named is deleted.
#[tokio::test]
async fn an_unreadable_create_is_deleted_and_not_repeated() {
    let t = start(near(), |j| j.state().create_token = TokenRoute::Unreadable).await;
    t.check().await;
    assert_eq!(t.last_report().2, Some(TokenRenewalReason::Failed));
    let made = t.made();
    assert_eq!(made.len(), 1);
    t.wait("the unusable token is gone", || {
        (!t.live(made[0].0)).then_some(())
    })
    .await;
    t.check().await;
    assert_eq!(t.creates(), 1);
    assert!(t.live(t.token_id));
    t.finish().await;
}

/// Creates nobody answered may have made tokens: after a few a person is asked.
#[tokio::test]
async fn unanswered_creates_stop_after_three() {
    let t = start(near(), |_| {}).await;
    t.jira
        .state()
        .fail("POST", "/rest/pat/latest/tokens", 500, Value::Null, 10);
    for _ in 0..3 {
        let _ = t.connector.check_now(t.presence).await;
    }
    assert_eq!(t.last_report().2, Some(TokenRenewalReason::Failed));
    t.check().await;
    assert_eq!(t.creates(), 3);
    t.finish().await;
}

/// §Risks: delete by id refused → retried, and after three failures `manual`/`failed` and no
/// more rotation, so tokens never pile up.
#[tokio::test]
async fn a_delete_that_keeps_failing_is_reported_and_stops_rotation() {
    for status in [403, 405, 500] {
        let t = start(near(), move |j| {
            j.state().delete_token = TokenRoute::Refused(status)
        })
        .await;
        t.check().await;
        t.wait("stored", || (t.stored().0 == 2).then_some(())).await;
        t.wait("reported", || {
            t.token_reports()
                .iter()
                .any(|r| report(r).2 == Some(TokenRenewalReason::Failed))
                .then_some(())
        })
        .await;
        // Each try also asks with the stored token when the first is another.
        let tried = t.deletes();
        assert!((3..=6).contains(&tried), "{tried}");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(t.deletes(), tried, "no more tries");
        // The new token is near its end too, and nothing is created.
        let made = t.made()[0].0;
        for token in &mut t.jira.state().tokens {
            if token.id == made {
                token.expiring_at = Some("2026-12-01T00:00:00.000+00:00".into());
            }
        }
        t.check().await;
        let (expires, renewal, reason) = t.last_report();
        assert_eq!(expires.as_deref(), Some("2026-12-01T00:00:00Z"));
        assert_eq!(
            (renewal, reason),
            (TokenRenewal::Manual, Some(TokenRenewalReason::Failed))
        );
        assert_eq!(t.creates(), 1, "{status}");
        t.finish().await;
    }
}

/// A Jira without the delete route answers 404: only a list without the id says it is gone.
#[tokio::test]
async fn a_404_on_delete_is_not_taken_for_done() {
    let t = start(near(), |j| {
        j.state().delete_token = TokenRoute::Refused(404)
    })
    .await;
    t.check().await;
    t.wait("reported", || {
        t.token_reports()
            .iter()
            .any(|r| report(r).2 == Some(TokenRenewalReason::Failed))
            .then_some(())
    })
    .await;
    assert!(t.live(t.token_id));
    t.finish().await;
}

/// `409 stale_version`: a person stored a token meanwhile. Theirs wins; the new one is
/// deleted.
#[tokio::test]
async fn a_conflict_keeps_the_persons_token_and_deletes_the_new_one() {
    let t = start(near(), |_| {}).await;
    t.h.core.fail_next_credential_writes(503, "unavailable", 3);
    t.check().await;
    let theirs = t.jira.state().new_token(NM, "by hand", Some(300)).value;
    t.h.core
        .add_connection(t.connection, 2, json!({"token": theirs}));
    t.serve(&theirs, 2);
    let new = t
        .made()
        .into_iter()
        .find(|m| m.2.starts_with("aurora-"))
        .unwrap();
    t.wait("the new token is deleted", || {
        (!t.live(new.0)).then_some(())
    })
    .await;
    assert_eq!(t.stored(), (2, theirs));
    assert!(
        t.live(t.token_id),
        "the old token is the person's to remove"
    );
    assert!(
        t.token_reports()
            .iter()
            .all(|r| report(r).2 != Some(TokenRenewalReason::Failed))
    );
    t.finish().await;
}

/// A `409` whose stored token never reaches this replica: the wait ends, a person is told,
/// neither token is deleted (the new one may be the stored one), and nothing more is made.
#[tokio::test]
async fn a_conflict_that_never_resolves_ends_and_is_reported() {
    let t = start(
        Options {
            tune: |s| s.conflict_wait = Duration::from_millis(400),
            ..near()
        },
        |_| {},
    )
    .await;
    t.h.core
        .fail_next_credential_writes(409, "stale_version", 10);
    t.check().await;
    t.wait("reported", || {
        t.token_reports()
            .iter()
            .any(|r| report(r).2 == Some(TokenRenewalReason::Failed))
            .then_some(())
    })
    .await;
    assert_eq!(
        t.last_report(),
        (
            Some("2026-12-08T00:00:00Z".into()),
            TokenRenewal::Manual,
            Some(TokenRenewalReason::Failed)
        )
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(t.deletes(), 0);
    assert!(t.live(t.token_id));
    t.check().await;
    assert_eq!(t.creates(), 1);
    t.finish().await;
}

/// `422 presence_account_mismatch` (renamed after the attach): the new token is deleted, the
/// old one kept, and a person is warned with the old token's expiry.
#[tokio::test]
async fn a_mismatch_deletes_the_new_token_and_keeps_the_old_one() {
    let t = start(near(), |_| {}).await;
    t.h.core
        .fail_next_credential_writes(422, "presence_account_mismatch", 1);
    t.check().await;
    t.wait("the new token is deleted", || {
        t.made().first().filter(|m| !t.live(m.0)).map(|_| ())
    })
    .await;
    assert!(t.live(t.token_id));
    assert_eq!(t.stored().0, 1);
    assert_eq!(
        t.last_report(),
        (
            Some("2026-12-08T00:00:00Z".into()),
            TokenRenewal::Manual,
            Some(TokenRenewalReason::Failed)
        )
    );
    t.check().await;
    assert_eq!(t.creates(), 1);
    // The agent still works with the old token.
    data(&t.op("message.post", t.post(THREAD, json!({}))).await);
    t.finish().await;
}

#[tokio::test]
async fn a_renamed_account_is_not_rotated() {
    let t = start(near(), |_| {}).await;
    {
        let mut st = t.jira.state();
        let mut user = st.users.remove(NM).unwrap();
        user.name = "renamed".into();
        st.users.insert("renamed".into(), user);
        for token in &mut st.tokens {
            token.user = "renamed".into();
        }
    }
    t.check().await;
    assert_eq!(t.last_report().2, Some(TokenRenewalReason::Failed));
    assert_eq!(t.creates(), 0);
    t.finish().await;
}

/// The new token is kept for the whole host: a lease lost before the write-back loses
/// nothing, and the old token stays until it is stored.
#[tokio::test]
async fn a_lost_lease_keeps_the_unsaved_token() {
    let t = start(near(), |_| {}).await;
    t.h.core
        .fail_next_credential_writes(503, "unavailable", 10_000);
    t.check().await;
    t.wait("the first try", || {
        (!t.h.core.credential_attempts().is_empty()).then_some(())
    })
    .await;
    t.lose_lease().await;
    assert!(t.live(t.token_id));
    t.h.core.fail_next_credential_writes(503, "unavailable", 0);
    t.reopen(&t.token, 1);
    t.wait("stored", || (t.stored().0 == 2).then_some(())).await;
    t.wait("the old token is gone", || {
        (!t.live(t.token_id)).then_some(())
    })
    .await;
    assert_eq!(t.creates(), 1);
    t.finish().await;
}

#[tokio::test]
async fn the_daily_check_runs_with_the_first_poll() {
    let t = start(
        Options {
            tune: |s| s.check_on_start = true,
            ..near()
        },
        |_| {},
    )
    .await;
    t.wait("stored", || (t.stored().0 == 2).then_some(())).await;
    t.finish().await;
}

/// An operation that took the old token just before a rotation deleted it gets a `401` from
/// Jira. That is no dead token: it goes on with the new one, so the core never hears
/// `credential_dead` for it.
#[tokio::test]
async fn an_operation_in_flight_during_a_rotation_uses_the_new_token() {
    let t = start(near(), |_| {}).await;
    t.jira.state().delays.push((
        "GET".into(),
        "/rest/api/2/issue/501?fields=project".into(),
        Duration::from_millis(1500),
    ));
    let post = t.op("message.post", t.post(THREAD, json!({})));
    let rotate = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        t.check().await;
        t.wait("the old token is gone", || {
            (!t.live(t.token_id)).then_some(())
        })
        .await;
    };
    let (r, ()) = tokio::join!(post, rotate);
    data(&r);
    assert_eq!(t.comments(ISSUE).len(), 1);
    t.finish().await;
}

#[test]
fn the_days_the_tests_run_in() {
    assert_eq!(jira_driver::today().to_string(), "2026-11-28");
}
