//! Reading Jira wiki markup (docs/27 §Receiving, §Rendering, D-460): which users a text
//! mentions, and the text as the agent reads it.
//!
//! On Jira Data Center 10.3.28 `[~name]` and `[words|~name]` notify, in monospace and tables
//! too; escaped (`\[~name]`) and inside `{code}` or `{noformat}` blocks they do not.

use std::ops::Range;

/// One live user mention: where the whole `[…]` stands, and the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub range: Range<usize>,
    pub name: String,
}

const MAX_NAME_CHARS: usize = 255;

/// The length of a `{code…}` or `{noformat…}` macro tag starting `text`, and which it is.
fn block_tag(text: &str) -> Option<(usize, &'static str)> {
    let rest = text.strip_prefix('{')?;
    ["code", "noformat"].into_iter().find_map(|name| {
        let head = rest.get(..name.len())?;
        if !head.eq_ignore_ascii_case(name) {
            return None;
        }
        let after = &rest[name.len()..];
        if after.starts_with('}') {
            return Some((name.len() + 2, name));
        }
        let params = after.strip_prefix(':')?;
        let end = params.find(['}', '\n'])?;
        params[end..]
            .starts_with('}')
            .then_some((name.len() + 3 + end, name))
    })
}

/// Where the block that `tag` closes ends: past the next `{tag}`.
fn closer(text: &str, tag: &str) -> Option<usize> {
    let wanted = format!("{{{tag}}}");
    let lower = text.to_ascii_lowercase();
    lower.find(&wanted).map(|i| i + wanted.len())
}

/// Every mention of `text` that Jira would notify.
pub fn mentions(text: &str) -> Vec<Found> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let c = rest.chars().next().unwrap_or(' ');
        if c == '\\' {
            // An escape takes the next character.
            i += 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
            continue;
        }
        if c == '{'
            && let Some((len, tag)) = block_tag(rest)
        {
            // A block that never ends is not known to be code: nothing after it is read,
            // so no one is woken by text nobody can say Jira shows.
            let Some(end) = closer(&rest[len..], tag) else {
                break;
            };
            i += len + end;
            continue;
        }
        if c == '['
            && let Some(end) = rest
                .find([']', '\n'])
                .filter(|e| rest[*e..].starts_with(']'))
        {
            let inner = &rest[1..end];
            let target = inner.rsplit('|').next().unwrap_or(inner);
            if let Some(name) = target.strip_prefix('~')
                && !name.is_empty()
                && name.chars().count() <= MAX_NAME_CHARS
                && !name.contains(['[', '\\'])
            {
                out.push(Found {
                    range: i..i + end + 1,
                    name: name.to_owned(),
                });
                i += end + 1;
                continue;
            }
        }
        i += c.len_utf8();
    }
    out
}

/// Whether `text` mentions the user `name` itself (Jira's names ignore case).
pub fn mentions_user(text: &str, name: &str) -> bool {
    !name.is_empty()
        && mentions(text)
            .iter()
            .any(|m| m.name.to_lowercase() == name.to_lowercase())
}

/// Keeps text a person typed from forming the neutral mention tokens.
pub fn neutralize_tokens(text: &str) -> String {
    text.replace("<@", "<\u{200B}@").replace("<#", "<\u{200B}#")
}

/// `text` with every live mention replaced by what `with` says (`None`: left as typed).
pub fn replace(text: &str, mut with: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for m in mentions(text) {
        let Some(new) = with(&m.name) else {
            continue;
        };
        out.push_str(&text[at..m.range.start]);
        out.push_str(&new);
        at = m.range.end;
    }
    out.push_str(&text[at..]);
    out
}

/// The attachment names a text shows: `[^file]`, `!file!` and `!file|…!`.
pub fn attachment_names(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |name: &str| {
        if !name.is_empty() && !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
    };
    for line in text.lines() {
        for (i, _) in line.match_indices("[^") {
            if let Some(end) = line[i + 2..].find(']') {
                add(&line[i + 2..i + 2 + end]);
            }
        }
        let mut rest = line;
        while let Some(open) = rest.find('!') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('!') else {
                break;
            };
            let name = after[..close].split('|').next().unwrap_or_default();
            if name.starts_with(char::is_whitespace) || name.ends_with(char::is_whitespace) {
                // Not an image: the second `!` may open one.
                rest = &after[close..];
                continue;
            }
            add(name);
            rest = &after[close + 1..];
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn only_a_live_mention_of_the_name_counts() {
        for yes in [
            "[~nm] look",
            "please [~NM].",
            "{{[~nm]}}",
            "||[~nm]||",
            "[the bot|~nm]",
            "bq. [~nm]",
            "{quote}\n[~nm]\n{quote}",
            "{code}\nx\n{code}\n[~nm]",
            "{noformat}x{noformat} [~nm]",
            "{color:red}[~nm]{color}",
        ] {
            assert!(mentions_user(yes, "nm"), "{yes}");
        }
        for no in [
            r"\[~nm]",
            "[~nmx]",
            "[~nm-team]",
            "[nm]",
            "~nm",
            "@nm",
            "[~nm\n]",
            "{code}\n[~nm]\n{code}",
            "{code:java}[~nm]{code}",
            "{noformat}\n[~nm]\n{noformat}",
            "{CODE}[~nm]{code}",
            "{noformat}\n[~nm]",
            "[~nm|https://e.org]",
        ] {
            assert!(!mentions_user(no, "nm"), "{no}");
        }
    }

    #[test]
    fn attachments_a_text_shows() {
        assert_eq!(
            attachment_names("wow! see [^log.txt] and !shot.png|thumbnail! !two.png!"),
            ["log.txt", "shot.png", "two.png"]
        );
    }
}
