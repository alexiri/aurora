//! The rules of a git source that skill libraries and agent template sources share (C-1122,
//! C-1123, C-1126): the address, the folder and ref, the token input and the sealed token. Each
//! caller maps `Invalid` and secret errors to its own codes and log lines.

use aurora_core::Secret;
use aurora_core::git_url::{self, UrlError};
use aurora_registry::library;
use aurora_secrets::{SealContext, SecretError, SecretRef, ValueSource};
use serde_json::json;

use super::git::Token;
use crate::app::AppState;

/// Why a source input was refused.
pub enum Invalid {
    Url(UrlError),
    /// An IP-literal host the destination guard does not permit.
    AddressRefused,
    Field {
        pointer: &'static str,
        message: &'static str,
    },
}

/// A parsed, normalized source address: what is stored and read (C-1123).
#[derive(Debug, Clone)]
pub struct SourceAddr {
    pub url: String,
    pub repo: String,
    pub reference: Option<String>,
    pub path: String,
}

fn field(pointer: &'static str, message: &'static str) -> Invalid {
    Invalid::Field { pointer, message }
}

pub fn check_ref(r: &str) -> Result<(), Invalid> {
    library::check_ref(r).map_err(|_| {
        field(
            "/ref",
            "a branch, tag or commit: letters, digits and `._/-`",
        )
    })
}

/// Validated source folder: at most 4 plain segments, no `.`/`..` (C-1103).
pub fn normalize_path(p: &str) -> Result<String, Invalid> {
    let p = p.trim().trim_matches('/');
    if p.is_empty() {
        return Ok(String::new());
    }
    let segs: Vec<&str> = p.split('/').collect();
    let ok = segs.len() <= 4
        && p.len() <= 200
        && segs.iter().all(|s| {
            !s.is_empty()
                && *s != "."
                && *s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        });
    if ok {
        Ok(p.to_owned())
    } else {
        Err(field(
            "/path",
            "at most 4 folder names of letters, digits, `.`, `_` and `-`",
        ))
    }
}

/// Parses `url` (C-1123); `ref`/`path` from a page URL only when the fields are absent.
pub fn address(
    state: &AppState,
    url: &str,
    reference: Option<&str>,
    path: Option<&str>,
) -> Result<SourceAddr, Invalid> {
    let a = git_url::parse(url).map_err(Invalid::Url)?;
    // An IP-literal host is checked against the destination guard now (and again at dial time).
    if let Some(ip) = a.ip_literal()
        && !state.connect.allow.load().permits(ip, &ip.to_string())
    {
        return Err(Invalid::AddressRefused);
    }
    let reference = match reference {
        Some(r) => Some(r.to_owned()),
        None => a.ref_hint.clone(),
    }
    .filter(|r| !r.is_empty());
    if let Some(r) = &reference {
        check_ref(r)?;
    }
    let path = normalize_path(path.or(a.path_hint.as_deref()).unwrap_or(""))?;
    Ok(SourceAddr {
        url: a.url.clone(),
        repo: a.repo_display.clone(),
        reference,
        path,
    })
}

/// The token of a request (C-1122): 1..1024 printable ASCII without whitespace; the user name
/// 1..100 of `[A-Za-z0-9._@-]`, default `x-access-token`; a user name needs a token.
pub fn token_input(token: Option<&str>, username: Option<&str>) -> Result<Option<Token>, Invalid> {
    let Some(t) = token else {
        if username.is_some() {
            return Err(field("/token_username", "a user name needs a token"));
        }
        return Ok(None);
    };
    if t.is_empty() || t.len() > 1024 || !t.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(field(
            "/token",
            "1 to 1024 printable characters without spaces",
        ));
    }
    let username = username.unwrap_or("x-access-token");
    if username.is_empty()
        || username.len() > 100
        || !username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'@' | b'-'))
    {
        return Err(field(
            "/token_username",
            "1 to 100 letters, digits, `.`, `_`, `@` or `-`",
        ));
    }
    Ok(Some(Token {
        username: username.to_owned(),
        token: Secret::new(t.to_owned()),
    }))
}

/// Seals a token under `ctx` and returns the column value.
pub async fn seal(state: &AppState, ctx: &SealContext, t: &Token) -> Result<String, SecretError> {
    let plain = json!({"username": t.username, "token": t.token.expose()}).to_string();
    let r = state
        .vault
        .seal(ctx, Secret::new(plain.into_bytes()))
        .await?;
    Ok(r.to_column())
}

/// A sealed token opened under `ctx`; `None` when it could not be opened.
pub async fn unseal(state: &AppState, ctx: &SealContext, token_ref: &str) -> Option<Token> {
    let r: SecretRef = token_ref.parse().ok()?;
    let plain = state.vault.open(ctx, &r).await.ok()?;
    let v: serde_json::Value = serde_json::from_slice(plain.expose()).ok()?;
    Some(Token {
        username: v["username"].as_str()?.to_owned(),
        token: Secret::new(v["token"].as_str()?.to_owned()),
    })
}

/// Deletes a sealed value held in an external store; a reference that does not parse has none.
pub async fn discard(
    state: &AppState,
    ctx: &SealContext,
    token_ref: &str,
) -> Result<(), SecretError> {
    let Ok(r) = token_ref.parse::<SecretRef>() else {
        return Ok(());
    };
    state.vault.discard(ctx, &r, ValueSource::Managed).await
}
