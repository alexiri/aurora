//! The account token's expiry and renewal (docs/26 §Rotation, `13 §5.13`).
//!
//! GitLab makes the old token inactive when it rotates, so from that moment the new token is the
//! only working one. It is kept for the whole host and used, and the write-back is retried, until
//! the core answers `200` (stored) or `409` (another token is stored).

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use aurora_connector_sdk::ClientError;
use aurora_protocol::connector::*;
use chrono::NaiveDate;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::api::{R, Session, Token, lock, map_status};
use crate::integ::{Account, Integ, parse};
use crate::todos::User;
use crate::unsaved::{self, End, Pending};

/// The scope that lets a token act as any other user (`Sudo` header, `sudo` parameter). A token
/// that carries it is never used (docs/26 §Acting as another user).
const SUDO: &str = "sudo";
pub const SUDO_REFUSED: &str =
    "This token can act as other GitLab users (sudo scope). Create one without it.";

pub fn can_act_as_others(scopes: &[String]) -> bool {
    scopes.iter().any(|s| s == SUDO)
}

fn refused() -> OpError {
    OpError::new(ErrorCode::Invalid, SUDO_REFUSED)
}

/// Whether the account's served token may be used at all: its scopes are read once per served
/// version, before its first use. An error means it must not be used now.
pub async fn allowed(integ: &Integ, account: &Account) -> R<()> {
    // The version first: a token that changes in between is then read again, never passed.
    let version = {
        let st = lock(&account.state);
        if st.cleared == Some(st.served_version) {
            return Ok(());
        }
        if st.refused == Some(st.served_version) {
            return Err(refused());
        }
        st.served_version
    };
    let token = account.token();
    let info = read_info(&integ.gl.session(&token, Some(&account.meter))).await?;
    let mut st = lock(&account.state);
    if can_act_as_others(&info.scopes) {
        st.refused = Some(version);
        return Err(refused());
    }
    st.cleared = Some(version);
    Ok(())
}

/// Whether the served version was found to be one that is never used.
pub fn is_refused(account: &Account) -> bool {
    let st = lock(&account.state);
    st.refused == Some(st.served_version)
}

#[derive(Debug, Deserialize)]
struct TokenInfo {
    /// Required: an answer that lists no scopes says nothing about what the token may do.
    scopes: Vec<String>,
    #[serde(default)]
    expires_at: Option<String>,
}

#[derive(Deserialize)]
struct Rotated {
    #[serde(default)]
    token: String,
    #[serde(default)]
    expires_at: Option<String>,
}

/// GitLab's expiry date as the instant the token stops working (midnight UTC).
pub fn timestamp(date: &str) -> String {
    format!("{date}T00:00:00Z")
}

/// The date GitLab names when a lifetime is longer than it allows
/// (`400 Bad request - Expiration date must be before 2027-11-28`; that date itself is
/// accepted, measured on CE 19.5.9).
pub fn latest_allowed(body: &Value) -> Option<NaiveDate> {
    let message = body.get("message")?.to_string();
    let (_, after) = message.split_once("must be before ")?;
    let date: String = after.chars().take(10).collect();
    NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok()
}

/// `POST /v1/connector/presence-report` with what is known of the token.
async fn report(
    integ: &Integ,
    account: &Account,
    expires_at: Option<&str>,
    reason: Option<TokenRenewalReason>,
) {
    let Some(core) = integ.core_client() else {
        return;
    };
    let report = PresenceReport {
        presence_id: account.presence_id,
        token: Some(TokenReport {
            expires_at: expires_at.map(timestamp),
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

async fn read_info(s: &Session<'_>) -> R<TokenInfo> {
    parse(s.get("/api/v4/personal_access_tokens/self").await?)
}

/// The expiry date of the session's token; `None` when it never expires.
pub async fn expiry(s: &Session<'_>) -> R<Option<String>> {
    Ok(read_info(s).await?.expires_at)
}

/// The daily check: reads the expiry, reports it, and renews the token when it is near.
pub async fn check(integ: &Arc<Integ>, account: &Arc<Account>) -> R<()> {
    // Nothing is rotated while a rotation is under way or not yet stored.
    if lock(&account.state)
        .connection
        .is_some_and(|c| integ.settings.unsaved.busy(c))
    {
        return Ok(());
    }
    let token = account.token();
    let s = integ.gl.session(&token, Some(&account.meter));
    let info = read_info(&s).await?;
    let Some(expires) = info.expires_at.as_deref() else {
        report(integ, account, None, Some(TokenRenewalReason::NoExpiry)).await;
        return Ok(());
    };
    if !info.scopes.iter().any(|s| s == "api") {
        report(
            integ,
            account,
            Some(expires),
            Some(TokenRenewalReason::MissingScope),
        )
        .await;
        return Ok(());
    }
    let Ok(date) = NaiveDate::parse_from_str(expires, "%Y-%m-%d") else {
        report(integ, account, None, Some(TokenRenewalReason::Failed)).await;
        return Ok(());
    };
    let settings = integ.dynamic();
    let today = integ.settings.today();
    if (date - today).num_days() >= settings.rotate_days_before {
        report(integ, account, Some(expires), None).await;
        return Ok(());
    }
    rotate(integ, account, expires, settings.token_lifetime_days, None)
        .await
        .map(|_| ())
}

/// Renews the account's token. `current` is the expiry of the stored token, read just before.
/// `Some` follows the write-back to its end: the stored version, or why nothing was stored.
/// `expected_version` replaces the served version (tests).
///
/// The work runs as a task of its own: once GitLab is asked, its answer must be taken even if
/// whoever asked is gone (a lost lease ends the poll loop), or the new token is lost.
pub async fn rotate(
    integ: &Arc<Integ>,
    account: &Arc<Account>,
    current: &str,
    lifetime_days: i64,
    expected_version: Option<u64>,
) -> R<Option<watch::Receiver<End>>> {
    let task = tokio::spawn(rotate_now(
        integ.clone(),
        account.clone(),
        current.to_owned(),
        lifetime_days,
        expected_version,
    ));
    task.await
        .map_err(|_| OpError::new(ErrorCode::Unavailable, "the rotation did not finish"))?
}

async fn rotate_now(
    integ: Arc<Integ>,
    account: Arc<Account>,
    current: String,
    lifetime_days: i64,
    expected_version: Option<u64>,
) -> R<Option<watch::Receiver<End>>> {
    let (integ, account, current) = (&integ, &account, current.as_str());
    let token = account.token();
    let s = integ.gl.session(&token, Some(&account.meter));
    let manual = |reason| report(integ, account, Some(current), Some(reason));
    let (connection, served, username) = {
        let st = lock(&account.state);
        (st.connection, st.served_version, st.username.clone())
    };
    let expected = expected_version.unwrap_or(served);
    let Some(connection) = connection else {
        manual(TokenRenewalReason::Failed).await;
        return Ok(None);
    };
    // One rotation of a connection at a time, across every opening of its integration.
    let Some(reservation) = integ.settings.unsaved.reserve(connection) else {
        return Ok(None);
    };
    // A renamed account: the core would refuse its new token, and rotating would leave the
    // stored one dead. The old one keeps working while a person is warned.
    let me: User = parse(s.get("/api/v4/user").await?)?;
    if !me.username.eq_ignore_ascii_case(&username) {
        tracing::warn!("the account was renamed after it was attached; its token is not renewed");
        manual(TokenRenewalReason::Failed).await;
        return Ok(None);
    }
    let mut until = integ.settings.today() + chrono::Days::new(lifetime_days.max(1) as u64);
    let mut retried = false;
    let rotated: Rotated = loop {
        let reply = s
            .raw(
                Method::POST,
                "/api/v4/personal_access_tokens/self/rotate",
                Some(&json!({"expires_at": until.format("%Y-%m-%d").to_string()})),
            )
            .await?;
        match reply.status {
            200 | 201 => break parse(reply.body)?,
            400 if !retried => match latest_allowed(&reply.body) {
                Some(max) if max < until => {
                    retried = true;
                    until = max;
                }
                _ => {
                    manual(TokenRenewalReason::Refused).await;
                    return Ok(None);
                }
            },
            404 => {
                manual(TokenRenewalReason::NotSupported).await;
                return Ok(None);
            }
            400 | 403 | 422 => {
                manual(TokenRenewalReason::Refused).await;
                return Ok(None);
            }
            status => return Err(map_status(status, reply.retry_after)),
        }
    };
    if rotated.token.is_empty() {
        manual(TokenRenewalReason::Failed).await;
        return Ok(None);
    }
    let new = Token::new(rotated.token);
    let expires_at = rotated.expires_at.as_deref().map(timestamp);
    let (pending, end) =
        unsaved::pending(connection, new, expected, expires_at, current.to_owned());
    // Kept for the whole host before anything else can happen to it.
    reservation.fill(pending);
    tracing::info!(presence = %account.presence_id, "the account token was renewed; storing it");
    Ok(Some(end))
}

/// Stores the account's unsaved token, whenever there is one, while the presence is served
/// here. It stops with the presence or the integration; the token stays, and whoever serves the
/// connection next goes on.
pub async fn saver(integ: Arc<Integ>, account: Arc<Account>) {
    let mut stopped = account.stopped();
    let mut added = integ.settings.unsaved.subscribe();
    let work = async {
        loop {
            let connection = lock(&account.state).connection;
            match connection.and_then(|c| integ.settings.unsaved.pending(c)) {
                Some(pending) => {
                    let end = store(&integ, &account, &pending).await;
                    integ.settings.unsaved.finish(&pending, end);
                }
                None => {
                    if added.changed().await.is_err() {
                        return;
                    }
                }
            }
        }
    };
    tokio::select! {
        () = work => {}
        _ = stopped.wait_for(|s| *s) => {}
        () = integ.handle.closed() => {}
    }
}

/// Stores the token, however long it takes: ends only with `200` or `409`.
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
            return Ok(version);
        }
        let Some(core) = integ.core_client() else {
            tokio::time::sleep(first).await;
            continue;
        };
        let wait = match core.write_credentials(&request).await {
            Ok(r) => {
                stored(account, p, r.version);
                return Ok(r.version);
            }
            Err(ClientError::Status { status: 409, .. }) => {
                return conflict(integ, account, p).await;
            }
            // The core will not take this token (the account was renamed in between): the
            // stored one is dead, so a person is asked for a new one now, with the stored
            // token's real expiry. A rename back lets a later retry through.
            Err(ClientError::Status {
                status: 422,
                ref code,
                ..
            }) => {
                tracing::error!(code, "the core refused the renewed token");
                if !p.told.swap(true, Ordering::SeqCst) {
                    report(
                        integ,
                        account,
                        Some(&p.stored_expiry),
                        Some(TokenRenewalReason::UnsavedRotation),
                    )
                    .await;
                }
                integ.settings.refused_retry
            }
            Err(e) => {
                tracing::warn!(error = %e, "storing the renewed token failed; retrying");
                let now = delay;
                delay = (delay * 2).min(most);
                now
            }
        };
        sleep_while_unchanged(account, p, wait).await;
    }
}

/// Waits, but not past a configuration change (a person's new token ends the wait early).
async fn sleep_while_unchanged(account: &Account, p: &Pending, wait: Duration) {
    let until = tokio::time::Instant::now() + wait;
    while lock(&account.state).served_version == p.expected_version {
        tokio::select! {
            () = tokio::time::sleep_until(until) => return,
            () = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
}

/// The configuration already serves the new token: an earlier attempt was stored although its
/// answer was lost.
fn already_stored(account: &Account, p: &Pending) -> Option<u64> {
    let st = lock(&account.state);
    (st.served == p.token).then_some(st.served_version)
}

fn stored(account: &Account, p: &Pending, version: u64) {
    let mut st = lock(&account.state);
    if st.served_version == p.expected_version {
        st.served = p.token.clone();
        st.served_version = version;
    }
}

/// `409 stale_version`: another token was stored. It may be this one (a retry after a lost
/// answer), so nothing is revoked before the configuration shows which; a person's token wins,
/// and the one made here is revoked.
async fn conflict(integ: &Integ, account: &Account, p: &Pending) -> Result<u64, String> {
    while lock(&account.state).served_version == p.expected_version {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if let Some(version) = already_stored(account, p) {
        return Ok(version);
    }
    let own = integ.gl.session(&p.token, Some(&account.meter));
    if let Err(e) = own.delete("/api/v4/personal_access_tokens/self").await {
        tracing::warn!(
            code = e.code.as_str(),
            "the unused renewed token could not be revoked"
        );
    }
    Err("stale_version: another token was stored".to_owned())
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_maximum_is_read_from_its_refusal() {
        let body =
            json!({"message": "400 Bad request - Expiration date must be before 2027-11-28"});
        assert_eq!(latest_allowed(&body), NaiveDate::from_ymd_opt(2027, 11, 28));
        assert_eq!(latest_allowed(&json!({"message": "nope"})), None);
        assert_eq!(latest_allowed(&json!({})), None);
    }
}
