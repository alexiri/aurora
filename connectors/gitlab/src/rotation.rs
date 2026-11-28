//! The account token's expiry and renewal (docs/26 §Rotation, `13 §5.13`).
//!
//! GitLab makes the old token inactive when it rotates, so from that moment the new token is the
//! only working one. It is kept in memory and in use, and the write-back is retried, until the
//! core answers `200` (stored) or `409` (another token is stored).

use std::sync::Arc;
use std::time::Duration;

use aurora_connector_sdk::ClientError;
use aurora_protocol::connector::*;
use chrono::NaiveDate;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::api::{R, Session, Token, lock, map_status};
use crate::integ::{Account, Integ, Unsaved, parse};
use crate::todos::User;

#[derive(Debug, Deserialize)]
struct TokenInfo {
    #[serde(default)]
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
    // Nothing is rotated while a rotation is not yet stored.
    if lock(&account.state).unsaved.is_some() {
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
    rotate(
        integ,
        account,
        &s,
        expires,
        settings.token_lifetime_days,
        None,
    )
    .await
    .map(|_| ())
}

/// Renews the account's token. `current` is the expiry of the stored token, read just before.
/// `Some` receives the write-back's end: the stored version, or why nothing was stored.
/// `expected_version` replaces the served version (tests).
pub async fn rotate(
    integ: &Arc<Integ>,
    account: &Arc<Account>,
    s: &Session<'_>,
    current: &str,
    lifetime_days: i64,
    expected_version: Option<u64>,
) -> R<Option<oneshot::Receiver<Result<u64, String>>>> {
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
    {
        let mut st = lock(&account.state);
        st.token = new.clone();
        st.unsaved = Some(Unsaved {
            expected_version: expected,
            expires_at: expires_at.clone(),
        });
    }
    tracing::info!(presence = %account.presence_id, "the account token was renewed; storing it");
    let (done, end) = oneshot::channel();
    tokio::spawn(write_back(
        integ.clone(),
        account.clone(),
        WriteBack {
            connection,
            expected,
            new,
            expires_at,
            stored_expiry: current.to_owned(),
        },
        done,
    ));
    Ok(Some(end))
}

struct WriteBack {
    connection: uuid::Uuid,
    expected: u64,
    new: Token,
    expires_at: Option<String>,
    /// The expiry of the token that is stored (and, since the rotation, dead).
    stored_expiry: String,
}

/// Stores the new token, however long it takes: until `200` or `409`, or until the integration
/// is closed on this replica.
async fn write_back(
    integ: Arc<Integ>,
    account: Arc<Account>,
    w: WriteBack,
    done: oneshot::Sender<Result<u64, String>>,
) {
    let end = tokio::select! {
        end = store(&integ, &account, &w) => end,
        () = integ.handle.closed() => Err("the integration was closed".to_owned()),
    };
    let _ = done.send(end);
}

async fn store(integ: &Integ, account: &Account, w: &WriteBack) -> Result<u64, String> {
    let request = CredentialsRequest {
        target: CredentialTarget {
            integration_id: None,
            presence_id: None,
            connection_id: Some(w.connection),
        },
        expected_version: w.expected,
        credentials: json!({"token": w.new.expose()}),
        expires_at: w.expires_at.clone(),
    };
    let (first, most) = integ.settings.writeback_backoff;
    let mut delay = first;
    let mut told = false;
    loop {
        let Some(core) = integ.core_client() else {
            return Err("not connected to a core".to_owned());
        };
        let wait = match core.write_credentials(&request).await {
            Ok(r) => {
                stored(account, w, r.version);
                return Ok(r.version);
            }
            Err(ClientError::Status { status: 409, .. }) => {
                return conflict(integ, account, w).await;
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
                if !told {
                    told = true;
                    report(
                        integ,
                        account,
                        Some(&w.stored_expiry),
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
        sleep_while_unsaved(account, w, wait).await;
        if let Some(version) = already_stored(account, w) {
            return Ok(version);
        }
    }
}

/// Waits, but not past a configuration change (a person's new token ends the wait early).
async fn sleep_while_unsaved(account: &Account, w: &WriteBack, wait: Duration) {
    let until = tokio::time::Instant::now() + wait;
    while lock(&account.state).served_version == w.expected {
        tokio::select! {
            () = tokio::time::sleep_until(until) => return,
            () = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
}

/// The configuration already serves the new token: an earlier attempt was stored although its
/// answer was lost.
fn already_stored(account: &Account, w: &WriteBack) -> Option<u64> {
    let mut st = lock(&account.state);
    (st.served == w.new).then(|| {
        st.unsaved = None;
        st.served_version
    })
}

fn stored(account: &Account, w: &WriteBack, version: u64) {
    let mut st = lock(&account.state);
    if st.served_version == w.expected {
        st.served = w.new.clone();
        st.served_version = version;
    }
    st.unsaved = None;
}

/// `409 stale_version`: another token was stored. It may be this one (a retry after a lost
/// answer), so nothing is revoked before the configuration shows which; a person's token wins,
/// and the one made here is revoked.
async fn conflict(integ: &Integ, account: &Account, w: &WriteBack) -> Result<u64, String> {
    loop {
        {
            let st = lock(&account.state);
            if st.served_version != w.expected {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if let Some(version) = already_stored(account, w) {
        return Ok(version);
    }
    let own = integ.gl.session(&w.new, Some(&account.meter));
    if let Err(e) = own.delete("/api/v4/personal_access_tokens/self").await {
        tracing::warn!(
            code = e.code.as_str(),
            "the unused renewed token could not be revoked"
        );
    }
    let mut st = lock(&account.state);
    st.unsaved = None;
    if st.token == w.new {
        st.token = st.served.clone();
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
