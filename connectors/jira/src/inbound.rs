//! Jira text → the neutral event (docs/27 §Receiving, §Rendering, D-460): mention tokens and
//! the issue's attachments a text shows.

use aurora_protocol::connector::{FileRef, MAX_EVENT_TEXT_CHARS, Mention, MentionKind};

use crate::api::Session;
use crate::integ::{Account, Integ};
use crate::model::Attachment;
use crate::wiki;

/// Distinct names of one message that are looked up.
const MAX_MENTIONS: usize = 20;
/// Files of one message (`files.max_count`).
pub const MAX_FILES: usize = 10;
pub const MAX_TITLE_CHARS: usize = 300;

/// Whether `h` is a handle the contract takes (`^[@~#][A-Za-z0-9][A-Za-z0-9._-]{0,63}$`).
pub fn handle_of(name: &str) -> Option<String> {
    let h = format!("@{name}");
    aurora_channels::content::valid_mention_handle(&h).then_some(h)
}

/// `[~name]` of a user Jira knows written as a neutral token, with who each one is. A name
/// that cannot be looked up stays as typed.
pub async fn tokenize(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    raw: &str,
) -> (String, Vec<Mention>) {
    let text = wiki::neutralize_tokens(raw);
    let own = account.name();
    let mut mentions: Vec<Mention> = Vec::new();
    // Lowercase name → its token.
    let mut known: Vec<(String, Option<String>)> = Vec::new();
    for found in wiki::mentions(&text) {
        let lower = found.name.to_lowercase();
        if known.iter().any(|(n, _)| *n == lower) || known.len() >= MAX_MENTIONS {
            continue;
        }
        let token = if lower == own.to_lowercase() {
            mentions.push(Mention {
                kind: MentionKind::Bot,
                reference: own.clone(),
                handle: handle_of(&own),
                label: None,
            });
            Some(format!("<@bot:{own}>"))
        } else {
            match integ.user_named(s, &found.name).await {
                Ok(Some(u)) if token_ref(&u.name) => {
                    mentions.push(Mention {
                        kind: MentionKind::User,
                        reference: u.name.clone(),
                        handle: handle_of(&u.name),
                        label: Some(u.display_name.clone()).filter(|n| !n.is_empty()),
                    });
                    Some(format!("<@user:{}>", u.name))
                }
                _ => None,
            }
        };
        known.push((lower, token));
    }
    let out = wiki::replace(&text, |name| {
        let lower = name.to_lowercase();
        known
            .iter()
            .find(|(n, _)| *n == lower)
            .and_then(|(_, t)| t.clone())
    });
    (out.chars().take(MAX_EVENT_TEXT_CHARS).collect(), mentions)
}

/// Whether a user name can stand inside a neutral token.
fn token_ref(name: &str) -> bool {
    aurora_channels::content::parse_mention_token(&format!("@user:{name}")).is_some()
}

/// A history message's text: every live mention as `@name`.
pub fn readable(raw: &str) -> String {
    wiki::replace(&wiki::neutralize_tokens(raw), |name| {
        Some(format!("@{name}"))
    })
    .chars()
    .take(MAX_EVENT_TEXT_CHARS)
    .collect()
}

/// The issue's attachments that `text` shows.
pub fn files(text: &str, attachments: &[Attachment]) -> Vec<FileRef> {
    wiki::attachment_names(text)
        .iter()
        .filter_map(|name| attachments.iter().rev().find(|a| &a.filename == name))
        .filter(|a| !a.id.is_empty() && a.id.bytes().all(|b| b.is_ascii_digit()))
        .take(MAX_FILES)
        .map(|a| FileRef {
            reference: format!("attachment:{}", a.id),
            name: a.filename.clone(),
            content_type: if a.mime_type.is_empty() {
                "application/octet-stream".to_owned()
            } else {
                a.mime_type.clone()
            },
            size: a.size,
        })
        .collect()
}

/// A title as the contract takes it: one line, at most 300 characters, never empty.
pub fn title(raw: Option<&str>) -> String {
    let t: String = raw
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect();
    if t.trim().is_empty() {
        "(untitled)".to_owned()
    } else {
        t
    }
}
