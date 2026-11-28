//! Platform text → the neutral event (docs/26 §Receiving, `13 §4.1`): the direct-tag check,
//! mention tokens and the project uploads a note links.

use aurora_protocol::connector::{FileRef, Mention, MentionKind};

use crate::api::Session;
use crate::integ::{Account, Integ};
use crate::render;

/// Distinct names of one message that are looked up.
const MAX_MENTIONS: usize = 20;
/// Files of one message (`files.max_count`).
pub const MAX_FILES: usize = 10;
pub const MAX_TITLE_CHARS: usize = 300;

/// Whether `text` mentions `@username` itself, outside code: any letter case, at a word
/// boundary. A group the account belongs to is no direct tag.
pub fn mentions_account(text: &str, username: &str) -> bool {
    !username.is_empty()
        && render::rendered_mentions(&render::rendered_text(text))
            .iter()
            .any(|m| m.name.eq_ignore_ascii_case(username))
}

/// Keeps text a person typed from forming the neutral mention tokens.
pub fn neutralize_tokens(text: &str) -> String {
    text.replace("<@", "<\u{200B}@").replace("<#", "<\u{200B}#")
}

/// The text with every mention of a user written as a neutral token, and who each one is. A name
/// that cannot be looked up stays as typed.
pub async fn tokenize(
    integ: &Integ,
    s: &Session<'_>,
    account: &Account,
    raw: &str,
) -> (String, Vec<Mention>) {
    let text = neutralize_tokens(raw);
    let own = account.username();
    let mut mentions: Vec<Mention> = Vec::new();
    let mut known: Vec<(String, Option<String>)> = Vec::new();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for span in render::mention_spans(&text).into_iter().filter(|s| !s.open) {
        let lower = span.name.to_ascii_lowercase();
        let token = match known.iter().find(|(n, _)| *n == lower) {
            Some((_, t)) => t.clone(),
            None if known.len() < MAX_MENTIONS && !span.name.contains('/') => {
                let token = if lower.eq_ignore_ascii_case(&own) {
                    let id = account.user_ref();
                    mentions.push(Mention {
                        kind: MentionKind::Bot,
                        reference: id.clone(),
                        handle: Some(format!("@{own}")),
                        label: None,
                    });
                    Some(format!("<@bot:{id}>"))
                } else {
                    match integ.user_named(s, &span.name).await {
                        Ok(Some(u)) => {
                            let (kind, tag) = if u.bot {
                                (MentionKind::Bot, "bot")
                            } else {
                                (MentionKind::User, "user")
                            };
                            mentions.push(Mention {
                                kind,
                                reference: u.id.to_string(),
                                handle: Some(format!("@{}", u.username)),
                                label: Some(u.name.clone()).filter(|n| !n.is_empty()),
                            });
                            Some(format!("<@{tag}:{}>", u.id))
                        }
                        _ => None,
                    }
                };
                known.push((lower, token.clone()));
                token
            }
            None => None,
        };
        if let Some(token) = token {
            out.push_str(&text[at..span.start]);
            out.push_str(&token);
            at = span.end;
        }
    }
    out.push_str(&text[at..]);
    (out, mentions)
}

/// `upload:<project>:<secret>:<file name as the URL writes it>`.
pub fn upload_ref(project: u64, secret: &str, name: &str) -> String {
    format!("upload:{project}:{secret}:{name}")
}

/// The parts of an upload reference; `None` for anything that is not one.
pub fn parse_upload_ref(r: &str) -> Option<(u64, &str, &str)> {
    let mut parts = r.strip_prefix("upload:")?.splitn(3, ':');
    let project = parts.next()?.parse().ok()?;
    let secret = parts.next().filter(|s| is_secret(s))?;
    let name = parts.next().filter(|n| is_file_name(n))?;
    Some((project, secret, name))
}

fn is_secret(s: &str) -> bool {
    (16..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A single path segment, as a URL writes it. An encoded dot or slash could turn into a path
/// step on the way, so neither is taken.
fn is_file_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 500
        && n != "."
        && n != ".."
        && n.bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'/' | b'\\' | b'?' | b'#'))
        && !["%2f", "%2e"]
            .iter()
            .any(|e| n.to_ascii_lowercase().contains(e))
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()) {
        Some(e) => match e.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "pdf" => "application/pdf",
            "txt" | "log" => "text/plain",
            "json" => "application/json",
            "zip" => "application/zip",
            _ => "application/octet-stream",
        },
        None => "application/octet-stream",
    }
}

/// The uploads of project `project` that a note links (`/uploads/<secret>/<name>`).
pub fn uploads(project: u64, body: &str) -> Vec<FileRef> {
    let mut out: Vec<FileRef> = Vec::new();
    for dest in render::link_destinations(body) {
        let Some(rest) = dest.strip_prefix("/uploads/") else {
            continue;
        };
        let Some((secret, name)) = rest.split_once('/') else {
            continue;
        };
        if !is_secret(secret) || !is_file_name(name) {
            continue;
        }
        let reference = upload_ref(project, secret, name);
        if out.len() < MAX_FILES && !out.iter().any(|f| f.reference == reference) {
            let shown = percent_encoding::percent_decode_str(name)
                .decode_utf8_lossy()
                .into_owned();
            out.push(FileRef {
                content_type: content_type(&shown).to_owned(),
                reference,
                name: shown,
                // GitLab does not say; the core checks the size again when the bytes arrive.
                size: 0,
            });
        }
    }
    out
}

/// A title as the contract takes it: at most 300 characters, never empty.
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

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn only_a_direct_tag_counts() {
        for yes in [
            "@nm look",
            "please @NM.",
            "(@nm)",
            "**@nm**",
            "> @nm",
            "ping @nm, thanks",
            "_@nm_",
            "@nm&nbsp;look",
        ] {
            assert!(mentions_account(yes, "nm"), "{yes}");
        }
        for no in [
            "@nmx look",
            "x@nm.example",
            "@group look",
            "@nm/sub",
            "`@nm`",
            "```\n@nm\n```",
            "@nm-bot",
            // Groups whose names only begin like the account's.
            r"@nm\_x",
            "@nm&#45;team",
            "nm",
        ] {
            assert!(!mentions_account(no, "nm"), "{no}");
        }
    }

    #[test]
    fn the_uploads_of_a_note() {
        let secret = "0123456789abcdef0123456789abcdef";
        let body = format!(
            "see ![shot](/uploads/{secret}/a%20b.png) and [log](/uploads/{secret}/x.log) \
             [out](https://example.org/uploads/{secret}/y) `[c](/uploads/{secret}/z)` \
             [up](/uploads/{secret}/%2F..)"
        );
        let found = uploads(7, &body);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].name, "a b.png");
        assert_eq!(found[0].content_type, "image/png");
        assert_eq!(
            parse_upload_ref(&found[1].reference),
            Some((7, secret, "x.log"))
        );
        for bad in [
            "upload:7:zz:x",
            "upload:x:0123456789abcdef:x",
            "upload:7:0123456789abcdef:../x",
            "upload:7:0123456789abcdef:a/b",
            "upload:7:0123456789abcdef:%2e%2e",
            "upload:7:0123456789abcdef:%2E%2E",
            "upload:7:0123456789abcdef:a%2ebc",
            "7:0123456789abcdef:x",
        ] {
            assert!(parse_upload_ref(bad).is_none(), "{bad}");
        }
    }
}
