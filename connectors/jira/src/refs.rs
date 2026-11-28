//! The connector's own references (docs/27 §Receiving, §Posting): `thread_ref` is the issue,
//! apart from each group or role a comment may be restricted to; `message_ref` the issue (its
//! description) or one comment. A restricted comment's reference names who may read it too, so an
//! edit never writes into a comment that has become more open. Every reference the core hands
//! back is parsed strictly: its parts end up in API paths and in a `visibility`.

use std::fmt;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use crate::model::Visibility;

/// Every byte outside `A-Z a-z 0-9 - . _ ~` is encoded.
const VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
const MARK: &str = "#visibility:";
/// Jira's group and role names.
const MAX_VALUE_CHARS: usize = 255;
/// A reference must fit the contract's identifiers.
const MAX_REF_CHARS: usize = 400;

/// Whether the connector can keep an answer to a comment restricted like this: a group or a
/// role with a plain name. Anything else is refused: never delivered, never answered.
pub fn supported(v: &Visibility) -> bool {
    matches!(v.kind.as_str(), "group" | "role")
        && !v.value.is_empty()
        && v.value.chars().count() <= MAX_VALUE_CHARS
        && !v.value.chars().any(char::is_control)
        && Thread {
            issue: u64::MAX,
            visibility: Some(v.clone()),
        }
        .to_string()
        .len()
            <= MAX_REF_CHARS
}

fn number(s: &str) -> Option<u64> {
    (!s.is_empty() && s.len() <= 19 && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn write_visibility(f: &mut fmt::Formatter<'_>, v: Option<&Visibility>) -> fmt::Result {
    match v {
        None => Ok(()),
        Some(v) => write!(
            f,
            "{MARK}{}:{}",
            v.kind,
            utf8_percent_encode(&v.value, VALUE)
        ),
    }
}

/// `<type>:<value>` after the mark.
fn read_visibility(s: &str) -> Option<Visibility> {
    let (kind, value) = s.split_once(':')?;
    let v = Visibility {
        kind: kind.to_owned(),
        value: percent_decode_str(value).decode_utf8().ok()?.into_owned(),
    };
    supported(&v).then_some(v)
}

/// The rest of a reference after its numbers: nothing, or a visibility.
fn tail(s: &str) -> Option<Option<Visibility>> {
    if s.is_empty() {
        Some(None)
    } else {
        read_visibility(s.strip_prefix(MARK)?).map(Some)
    }
}

fn split_number(s: &str) -> Option<(u64, &str)> {
    let end = s
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(s.len());
    Some((number(&s[..end])?, &s[end..]))
}

/// One conversation (`thread_ref`): an issue as everyone who reads it sees it or, apart from
/// that, what is said in comments restricted to one group or role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub issue: u64,
    pub visibility: Option<Visibility>,
}

impl fmt::Display for Thread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "issue:{}", self.issue)?;
        write_visibility(f, self.visibility.as_ref())
    }
}

impl Thread {
    pub fn public(issue: u64) -> Self {
        Self {
            issue,
            visibility: None,
        }
    }

    /// Only the way the connector writes one is read: a reference that cannot be read back
    /// exactly is none, never the public thread.
    pub fn parse(s: &str) -> Option<Self> {
        let (issue, rest) = split_number(s.strip_prefix("issue:")?)?;
        let thread = Self {
            issue,
            visibility: tail(rest)?,
        };
        (thread.to_string() == s).then_some(thread)
    }
}

/// The issue itself (its description), or one comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageRef {
    Issue(Thread),
    Comment {
        issue: u64,
        comment: u64,
        /// Who may read the comment, as when the reference was made.
        visibility: Option<Visibility>,
    },
}

impl fmt::Display for MessageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Issue(t) => t.fmt(f),
            Self::Comment {
                issue,
                comment,
                visibility,
            } => {
                write!(f, "comment:{issue}:{comment}")?;
                write_visibility(f, visibility.as_ref())
            }
        }
    }
}

impl MessageRef {
    pub fn parse(s: &str) -> Option<Self> {
        let Some(rest) = s.strip_prefix("comment:") else {
            return Thread::parse(s).map(Self::Issue);
        };
        let (issue, rest) = split_number(rest)?;
        let (comment, rest) = split_number(rest.strip_prefix(':')?)?;
        let r = Self::Comment {
            issue,
            comment,
            visibility: tail(rest)?,
        };
        (r.to_string() == s).then_some(r)
    }

    pub fn issue(&self) -> u64 {
        match self {
            Self::Issue(t) => t.issue,
            Self::Comment { issue, .. } => *issue,
        }
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn references_round_trip() {
        for s in [
            "issue:501",
            "issue:501#visibility:role:Administrators",
            "issue:501#visibility:group:ops%20team%20%28restricted%29",
            "comment:501:1001",
            "comment:501:1001#visibility:role:Developers",
        ] {
            assert_eq!(MessageRef::parse(s).unwrap().to_string(), s);
        }
        let t = Thread::parse("issue:1#visibility:group:a%23b%3Ac%25").unwrap();
        assert_eq!(t.visibility.unwrap().value, "a#b:c%");
    }

    #[test]
    fn a_reference_that_cannot_be_read_back_exactly_is_none() {
        for s in [
            "",
            "issue:",
            "issue:x",
            "issue:1/..",
            "issue:1?a=b",
            "issue:1#visibility",
            "issue:1#visibility:",
            "issue:1#visibility:role:",
            "issue:1#visibility:user:ann",
            "issue:1#visibility:Role:x",
            "issue:1#internal",
            "issue:1#visibility:role:a b",
            "issue:1#visibility:role:%61",
            "issue:1#visibility:role:%0A",
            "issue:1#visibility:role:%FF",
            "comment:1",
            "comment:1:",
            "comment:1:2/3",
            "comment:1:2#visibility:everyone:x",
            "comment:1:2:3",
        ] {
            assert!(MessageRef::parse(s).is_none(), "{s}");
        }
        assert!(Thread::parse("comment:1:2").is_none());
    }

    #[test]
    fn only_a_plain_group_or_role_is_supported() {
        let v = |kind: &str, value: &str| Visibility {
            kind: kind.into(),
            value: value.into(),
        };
        assert!(supported(&v("role", "Developers")));
        assert!(supported(&v("group", "jira users")));
        for bad in [
            v("", "x"),
            v("user", "x"),
            v("role", ""),
            v("role", "a\nb"),
            v("group", &"é".repeat(200)),
        ] {
            assert!(!supported(&bad), "{bad:?}");
        }
    }
}
