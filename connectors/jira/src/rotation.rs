//! The account token's expiry and renewal (docs/27 §The token, §Rotation, `13 §5.13`).
//!
//! The new token is made first, with the current one, and the old one is deleted only after the
//! core has stored the new one, so the agent never lacks a working token. A create Jira refuses
//! (or answers unreadably) is not tried again until a person stores another token, and a token
//! that cannot be deleted stops further rotation, so tokens never pile up.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aurora_connector_sdk::ClientError;
use aurora_protocol::connector::*;
use chrono::{DateTime, Datelike, Utc};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::api::{R, Session, Token, lock, map_status, parse, unreadable};
use crate::integ::{Account, Integ, Settings};
use crate::model::{self, User};
use crate::unsaved::{End, Pending};

const TOKENS: &str = "/rest/pat/latest/tokens";
/// Creates that were never answered before rotation stops.
const UNANSWERED_MAX: u32 = 3;
/// Deletes Jira refused before rotation stops.
const RETIRE_MAX: u32 = 3;
/// How often the saver looks for something due.
const SAVER_TICK: Duration = Duration::from_millis(200);

/// What Jira says about the token in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expiry {
    At {
        id: u64,
        at: DateTime<Utc>,
    },
    Never {
        id: u64,
    },
    /// The list cannot be read, or the token in use cannot be told apart in it.
    Unreadable,
}

impl Expiry {
    pub fn timestamp(&self) -> Option<String> {
        match self {
            Self::At { at, .. } => Some(model::rfc3339(*at)),
            _ => None,
        }
    }
}

/// A Jira that keeps a token for ever writes the year 9999.
const NEVER_YEAR: i32 = 9999;

/// One listed token: its id and when it expires. `None`: the entry does not say.
fn entry(v: &Value) -> Option<(u64, Option<Option<DateTime<Utc>>>)> {
    let id = v.get("id")?.as_u64()?;
    let expiry = match v.get("expiringAt") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(e) => e
            .as_str()
            .and_then(model::time)
            .map(|at| (at.year() < NEVER_YEAR).then_some(at)),
    };
    Some((id, expiry))
}

/// The expiry of the session's token. Jira's list does not say which token asked, so it is the
/// one whose id the connector knows, else the account's only one unexpired by `clock` once the
/// list is here: a token is expired from its expiry instant on.
pub async fn expiry(s: &Session<'_>, known: Option<u64>, clock: &Settings) -> R<Expiry> {
    let reply = s.raw(Method::GET, TOKENS, None).await?;
    if !reply.ok() {
        return match reply.status {
            401 | 408 | 429 | 500..=599 => Err(map_status(reply.status, reply.retry_after)),
            _ => Ok(Expiry::Unreadable),
        };
    }
    let Some(list) = reply.body.as_array() else {
        return Ok(Expiry::Unreadable);
    };
    let entries: Vec<_> = list.iter().filter_map(entry).collect();
    let now = clock.now();
    let live: Vec<_> = entries
        .iter()
        .filter(|(_, e)| !matches!(e, Some(Some(at)) if *at <= now))
        .collect();
    // An entry that cannot be read could be the one in use.
    let only = match live.as_slice() {
        [only] if entries.len() == list.len() => Some(*only),
        _ => None,
    };
    let mine = known
        .and_then(|id| entries.iter().find(|(i, _)| *i == id))
        .or(only);
    Ok(match mine {
        Some((id, Some(Some(at)))) => Expiry::At { id: *id, at: *at },
        Some((id, Some(None))) => Expiry::Never { id: *id },
        _ => Expiry::Unreadable,
    })
}

/// `POST /v1/connector/presence-report` with what is known of the token.
pub async fn report(
    integ: &Integ,
    account: &Account,
    expires_at: Option<String>,
    reason: Option<TokenRenewalReason>,
) {
    let Some(core) = integ.core_client() else {
        return;
    };
    let report = PresenceReport {
        presence_id: account.presence_id,
        token: Some(TokenReport {
            expires_at,
            renewal: if reason.is_some() {
                TokenRenewal::Manual
            } else {
                TokenRenewal::Automatic
            },
            reason,
        }),
        poll: None,
    };
    if let Err(e) = core.presence_report(&report).await {
        tracing::warn!(error = %e, "the token report was not taken");
    }
}

/// The daily check: reads the expiry, reports it, and renews the token when it is near.
pub async fn check(integ: &Arc<Integ>, account: &Arc<Account>) -> R<()> {
    let (connection, version) = {
        let st = lock(&account.state);
        (st.connection, st.served_version)
    };
    // Nothing is rotated while a rotation is under way or not yet stored.
    if connection.is_some_and(|c| integ.settings.host.unsaved.busy(c)) {
        return Ok(());
    }
    let token = account.token();
    let s = integ.jira.session(&token, Some(&account.meter));
    let ledger = &integ.settings.host.ledger;
    let known = connection.and_then(|c| ledger.known_id(c, version));
    let current = expiry(&s, known, &integ.settings).await?;
    let (id, at) = match current {
        Expiry::Unreadable => {
            report(integ, account, None, Some(TokenRenewalReason::NotSupported)).await;
            return Ok(());
        }
        Expiry::Never { id } => {
            if let Some(c) = connection {
                ledger.learn(c, version, id);
            }
            report(integ, account, None, Some(TokenRenewalReason::NoExpiry)).await;
            return Ok(());
        }
        Expiry::At { id, at } => (id, at),
    };
    if let Some(c) = connection {
        ledger.learn(c, version, id);
        if let Some(why) = ledger.blocked(c, version) {
            report(integ, account, current.timestamp(), Some(why)).await;
            return Ok(());
        }
    }
    let settings = integ.dynamic();
    let today = integ.settings.today();
    if (at.date_naive() - today).num_days() >= settings.rotate_days_before {
        report(integ, account, current.timestamp(), None).await;
        return Ok(());
    }
    rotate(integ, account, (id, at), settings.token_lifetime_days, None)
        .await
        .map(|_| ())
}

/// Renews the account's token. `current` is the stored token's id and expiry, read just
/// before. `Some` follows the write-back to its end: the stored version, or why nothing was
/// stored. `expected_version` replaces the served version (tests).
///
/// The work runs as a task of its own: once Jira is asked, its answer must be taken even if
/// whoever asked is gone (a lost lease ends the poll loop).
pub async fn rotate(
    integ: &Arc<Integ>,
    account: &Arc<Account>,
    current: (u64, DateTime<Utc>),
    lifetime_days: i64,
    expected_version: Option<u64>,
) -> R<Option<watch::Receiver<End>>> {
    let task = tokio::spawn(rotate_now(
        integ.clone(),
        account.clone(),
        current,
        lifetime_days,
        expected_version,
    ));
    task.await
        .map_err(|_| OpError::new(ErrorCode::Unavailable, "the rotation did not finish"))?
}

/// The most days Jira says a token may live (`Token expiry length cannot exceed 365 days`).
pub fn most_days(body: &Value) -> Option<i64> {
    let message = body.get("error")?.as_str()?;
    let (_, after) = message.split_once("cannot exceed ")?;
    after.split_whitespace().next()?.parse().ok()
}

/// A token's name: Jira takes at most 40 characters.
pub fn token_name(presence: Uuid, day: chrono::NaiveDate) -> String {
    let id: String = presence.simple().to_string().chars().take(12).collect();
    format!("aurora-{id}-{}", day.format("%Y%m%d"))
}

#[derive(Deserialize)]
struct Made {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default, rename = "rawToken")]
    raw_token: Option<String>,
    #[serde(default, rename = "expiringAt")]
    expiring_at: Option<String>,
}

async fn rotate_now(
    integ: Arc<Integ>,
    account: Arc<Account>,
    (old_id, old_at): (u64, DateTime<Utc>),
    lifetime_days: i64,
    expected_version: Option<u64>,
) -> R<Option<watch::Receiver<End>>> {
    let (integ, account) = (&integ, &account);
    let token = account.token();
    let s = integ.jira.session(&token, Some(&account.meter));
    let ledger = &integ.settings.host.ledger;
    let (connection, served, name) = {
        let st = lock(&account.state);
        (st.connection, st.served_version, st.name.clone())
    };
    let stored_expiry = model::rfc3339(old_at);
    let manual = |why| report(integ, account, Some(stored_expiry.clone()), Some(why));
    let expected = expected_version.unwrap_or(served);
    let Some(connection) = connection else {
        manual(TokenRenewalReason::Failed).await;
        return Ok(None);
    };
    // One rotation of a connection at a time, across every opening of its integration.
    let Some(reservation) = integ.settings.host.unsaved.reserve(connection) else {
        return Ok(None);
    };
    // A renamed account: the core would refuse its new token. The old one keeps working
    // while a person is warned.
    let me: User = parse(s.get("/rest/api/2/myself").await?)?;
    if !me.name.eq_ignore_ascii_case(&name) {
        tracing::warn!("the account was renamed after it was attached; its token is not renewed");
        manual(TokenRenewalReason::Failed).await;
        return Ok(None);
    }
    let token_name = token_name(account.presence_id, integ.settings.today());
    let mut days = lifetime_days.max(1);
    let mut retried = false;
    let made: Made = loop {
        let request = json!({"name": token_name, "expirationDuration": days});
        let answer = s.raw(Method::POST, TOKENS, Some(&request)).await;
        let unanswered = match answer {
            Err(e) => e,
            Ok(reply) => match reply.status {
                200 | 201 => {
                    break serde_json::from_value(reply.body).unwrap_or(Made {
                        id: None,
                        raw_token: None,
                        expiring_at: None,
                    });
                }
                400 if !retried && most_days(&reply.body).is_some_and(|m| m > 0 && m < days) => {
                    retried = true;
                    days = most_days(&reply.body).unwrap_or(days);
                    continue;
                }
                400..=407 | 409..=428 => {
                    ledger.block(connection, served, TokenRenewalReason::Refused);
                    manual(TokenRenewalReason::Refused).await;
                    return Ok(None);
                }
                429 => return Err(map_status(429, reply.retry_after)),
                status => map_status(status, reply.retry_after),
            },
        };
        // Whether a token was made is unknown: a few such answers and a person is asked.
        if ledger.unanswered(connection) >= UNANSWERED_MAX {
            ledger.block(connection, served, TokenRenewalReason::Failed);
            manual(TokenRenewalReason::Failed).await;
            return Ok(None);
        }
        return Err(unanswered);
    };
    ledger.answered(connection);
    let (Some(new_id), Some(new)) = (made.id, made.raw_token.filter(|t| !t.is_empty())) else {
        // Something was made that cannot be used: never asked for again, and deleted when
        // Jira said which it is.
        if let Some(id) = made.id {
            ledger.retire(connection, id, token.clone());
        }
        ledger.block(connection, served, TokenRenewalReason::Failed);
        manual(TokenRenewalReason::Failed).await;
        return Ok(None);
    };
    let expires_at = made
        .expiring_at
        .as_deref()
        .and_then(model::time)
        .map(model::rfc3339);
    let (end, receiver) = watch::channel(None);
    // Kept for the whole host before anything else can happen to it.
    reservation.fill(Pending {
        connection,
        token: Token::new(new),
        new_id,
        old_id,
        expected_version: expected,
        expires_at,
        stored_expiry,
        told: AtomicBool::new(false),
        end,
    });
    tracing::info!(presence = %account.presence_id, "a new account token was made; storing it");
    Ok(Some(receiver))
}

/// Stores the account's new token, whenever there is one, and deletes the tokens that are to
/// go, while the presence is served here. It stops with the presence or the integration; what
/// is left stays, and whoever serves the connection next goes on.
pub async fn saver(integ: Arc<Integ>, account: Arc<Account>) {
    let mut stopped = account.stopped();
    let mut added = integ.settings.host.unsaved.subscribe();
    let work = async {
        loop {
            let (connection, paused) = {
                let st = lock(&account.state);
                (st.connection, st.paused)
            };
            if let Some(c) = connection {
                if let Some(pending) = integ.settings.host.unsaved.pending(c) {
                    let end = store(&integ, &account, &pending).await;
                    integ.settings.host.unsaved.finish(&pending, end);
                    continue;
                }
                if !paused {
                    retire(&integ, &account, c).await;
                }
            }
            tokio::select! {
                changed = added.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = tokio::time::sleep(SAVER_TICK) => {}
            }
        }
    };
    tokio::select! {
        () = work => {}
        _ = stopped.wait_for(|s| *s) => {}
        () = integ.handle.closed() => {}
    }
}

/// Deletes the comments Jira stored with the wrong restriction that could not be deleted at
/// once, until they are gone, while the presence is served here. A task of its own: nothing
/// that waits (a token write-back) may hold it up.
pub async fn sweeper(integ: Arc<Integ>, account: Arc<Account>) {
    let mut stopped = account.stopped();
    let work = async {
        loop {
            let (connection, paused) = {
                let st = lock(&account.state);
                (st.connection, st.paused)
            };
            if let Some(c) = connection.filter(|_| !paused) {
                sweep(&integ, &account, c).await;
            }
            tokio::time::sleep(SAVER_TICK).await;
        }
    };
    tokio::select! {
        () = work => {}
        _ = stopped.wait_for(|s| *s) => {}
        () = integ.handle.closed() => {}
    }
}

async fn sweep(integ: &Integ, account: &Account, connection: Uuid) {
    let ledger = &integ.settings.host.ledger;
    for due in ledger.unwanted_due(connection) {
        let token = account.token();
        let s = integ.jira.session(&token, Some(&account.meter));
        match crate::ops::delete_comment(&s, due.issue, &due.comment).await {
            Ok(()) => ledger.deleted(connection, &due.comment),
            Err(e) => {
                tracing::error!(
                    code = e.code.as_str(),
                    comment = %due.comment,
                    "a comment with the wrong restriction is still there"
                );
                let (first, longest) = integ.settings.writeback_backoff;
                ledger.not_deleted(connection, &due.comment, first, longest);
            }
        }
    }
}

/// Deletes the tokens that are due to go.
async fn retire(integ: &Integ, account: &Account, connection: Uuid) {
    let ledger = &integ.settings.host.ledger;
    for due in ledger.due(connection) {
        let current = account.token();
        let mut gone = delete(integ, account, &due.with, due.token_id).await;
        // The token to delete it with may be the one deleted, or replaced by a person.
        if !gone && current != due.with {
            gone = delete(integ, account, &current, due.token_id).await;
        }
        if gone {
            ledger.retired(connection, due.token_id);
            continue;
        }
        let after = Instant::now() + integ.settings.retire_retry;
        if ledger.retire_failed(connection, due.token_id, after) >= RETIRE_MAX {
            ledger.retired(connection, due.token_id);
            let version = account.version();
            ledger.block(connection, version, TokenRenewalReason::Failed);
            tracing::error!(
                token_id = due.token_id,
                "an old token could not be deleted in Jira"
            );
            let s = integ.jira.session(&current, Some(&account.meter));
            let known = ledger.known_id(connection, version);
            let expires = expiry(&s, known, &integ.settings)
                .await
                .ok()
                .and_then(|e| e.timestamp());
            report(integ, account, expires, Some(TokenRenewalReason::Failed)).await;
        }
    }
}

/// Whether the token `id` is surely gone.
async fn delete(integ: &Integ, account: &Account, with: &Token, id: u64) -> bool {
    let s = integ.jira.session(with, Some(&account.meter));
    match s.raw(Method::DELETE, &format!("{TOKENS}/{id}"), None).await {
        Ok(r) if r.ok() => true,
        // A Jira without the route answers 404 too: only a readable list without the id
        // says it is gone.
        Ok(r) if r.status == 404 => s
            .get(TOKENS)
            .await
            .ok()
            .and_then(|v| v.as_array().cloned())
            .is_some_and(|l| {
                l.iter()
                    .all(|t| t.get("id").and_then(Value::as_u64).is_some_and(|i| i != id))
            }),
        _ => false,
    }
}

/// Stores the new token, however long it takes: ends only with `200`, `409`, or the core
/// saying the account is not this connection's.
async fn store(integ: &Integ, account: &Account, p: &Pending) -> Result<u64, String> {
    let request = CredentialsRequest {
        target: CredentialTarget {
            integration_id: None,
            presence_id: None,
            connection_id: Some(p.connection),
        },
        expected_version: p.expected_version,
        credentials: json!({"token": p.token.expose()}),
        expires_at: p.expires_at.clone(),
    };
    let (first, most) = integ.settings.writeback_backoff;
    let mut delay = first;
    loop {
        if let Some(version) = already_stored(account, p) {
            return Ok(took(integ, p, version));
        }
        let Some(core) = integ.core_client() else {
            tokio::time::sleep(first).await;
            continue;
        };
        let wait = match core.write_credentials(&request).await {
            Ok(r) => {
                {
                    let mut st = lock(&account.state);
                    if st.served_version == p.expected_version {
                        st.served = p.token.clone();
                        st.served_version = r.version;
                    }
                }
                return Ok(took(integ, p, r.version));
            }
            Err(ClientError::Status { status: 409, .. }) => {
                return conflict(integ, account, p).await;
            }
            // The account was renamed in between: the stored token stays, the new one goes.
            Err(ClientError::Status {
                status: 422,
                ref code,
                ..
            }) if code == "presence_account_mismatch" => {
                tracing::warn!("the core refused the new token: another account's");
                let ledger = &integ.settings.host.ledger;
                ledger.retire(p.connection, p.new_id, account.token());
                ledger.block(p.connection, account.version(), TokenRenewalReason::Failed);
                report(
                    integ,
                    account,
                    Some(p.stored_expiry.clone()),
                    Some(TokenRenewalReason::Failed),
                )
                .await;
                return Err("presence_account_mismatch".to_owned());
            }
            // Another refusal may pass: a person is told once, and it is tried again.
            Err(ClientError::Status {
                status: 422,
                ref code,
                ..
            }) => {
                tracing::error!(code, "the core refused the new token");
                if !p.told.swap(true, Ordering::SeqCst) {
                    report(
                        integ,
                        account,
                        Some(p.stored_expiry.clone()),
                        Some(TokenRenewalReason::Failed),
                    )
                    .await;
                }
                integ.settings.refused_retry
            }
            Err(e) => {
                tracing::warn!(error = %e, "storing the new token failed; retrying");
                let now = delay;
                delay = (delay * 2).min(most);
                now
            }
        };
        sleep_while_unchanged(account, p, wait).await;
    }
}

/// The new token is the stored one: only now may the old one go.
fn took(integ: &Integ, p: &Pending, version: u64) -> u64 {
    let ledger = &integ.settings.host.ledger;
    ledger.learn(p.connection, version, p.new_id);
    ledger.retire(p.connection, p.old_id, p.token.clone());
    version
}

/// Waits, but not past a configuration change (a person's new token ends the wait early).
async fn sleep_while_unchanged(account: &Account, p: &Pending, wait: Duration) {
    let until = tokio::time::Instant::now() + wait;
    while account.version() == p.expected_version {
        tokio::select! {
            () = tokio::time::sleep_until(until) => return,
            () = tokio::time::sleep(SAVER_TICK) => {}
        }
    }
}

/// The configuration already serves the new token: an earlier attempt was stored although its
/// answer was lost.
fn already_stored(account: &Account, p: &Pending) -> Option<u64> {
    let st = lock(&account.state);
    (st.served == p.token).then_some(st.served_version)
}

/// `409 stale_version`: another token was stored. It may be this one (a retry after a lost
/// answer), so nothing is deleted before the configuration shows which; a person's token wins,
/// and the one made here is deleted.
async fn conflict(integ: &Integ, account: &Account, p: &Pending) -> Result<u64, String> {
    let until = tokio::time::Instant::now() + integ.settings.conflict_wait;
    while account.version() == p.expected_version {
        if tokio::time::Instant::now() >= until {
            // Which token is stored is unknown, the new one perhaps: neither is deleted,
            // nothing more is made, and a person is told.
            integ.settings.host.ledger.block(
                p.connection,
                p.expected_version,
                TokenRenewalReason::Failed,
            );
            report(
                integ,
                account,
                Some(p.stored_expiry.clone()),
                Some(TokenRenewalReason::Failed),
            )
            .await;
            return Err("stale_version: the stored token never arrived".to_owned());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if let Some(version) = already_stored(account, p) {
        return Ok(took(integ, p, version));
    }
    integ
        .settings
        .host
        .ledger
        .retire(p.connection, p.new_id, p.token.clone());
    Err("stale_version: another token was stored".to_owned())
}

/// The account's token as it is, for a report sent on demand (the conformance suite's hook).
pub async fn current(integ: &Integ, account: &Account) -> R<Expiry> {
    let (connection, version) = {
        let st = lock(&account.state);
        (st.connection, st.served_version)
    };
    let token = account.token();
    let s = integ.jira.session(&token, Some(&account.meter));
    let known = connection.and_then(|c| integ.settings.host.ledger.known_id(c, version));
    let e = expiry(&s, known, &integ.settings).await?;
    if let (Some(c), Expiry::At { id, .. } | Expiry::Never { id }) = (connection, &e) {
        integ.settings.host.ledger.learn(c, version, *id);
    }
    if e == Expiry::Unreadable {
        return Err(unreadable());
    }
    Ok(e)
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_token_name_fits_jiras_limit() {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 28).unwrap();
        let name = token_name(Uuid::from_u128(u128::MAX), day);
        assert_eq!(name, "aurora-ffffffffffff-20261128");
        assert!(name.chars().count() <= 40);
    }

    #[test]
    fn the_longest_lifetime_is_read_from_the_refusal() {
        assert_eq!(
            most_days(&json!({"error": "Token expiry length cannot exceed 90 days"})),
            Some(90)
        );
        assert_eq!(most_days(&json!({"error": "no"})), None);
        assert_eq!(most_days(&json!({})), None);
    }

    #[test]
    fn a_listed_expiry_is_read_and_for_ever_is_never() {
        let at = |v: Value| entry(&v).and_then(|(_, e)| e);
        assert!(matches!(
            at(json!({"id": 1, "expiringAt": "2027-02-26T22:51:53.295+00:00"})),
            Some(Some(_))
        ));
        assert_eq!(
            at(json!({"id": 1, "expiringAt": "9999-12-31T00:00:00.000+00:00"})),
            Some(None)
        );
        assert_eq!(at(json!({"id": 1, "expiringAt": null})), Some(None));
        assert_eq!(at(json!({"id": 1})), None);
        assert_eq!(at(json!({"id": 1, "expiringAt": "soon"})), None);
    }
}
