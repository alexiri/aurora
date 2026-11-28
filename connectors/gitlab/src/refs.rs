//! The connector's own references: `thread_ref` is the item, `message_ref` a note in one of its
//! discussions (docs/26 §Receiving). Every reference the core hands back is parsed strictly: the
//! parts end up in API paths.

use std::fmt;

/// The kinds of item the connector delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ItemType {
    Issue,
    MergeRequest,
    WorkItem,
}

impl ItemType {
    pub fn name(self) -> &'static str {
        match self {
            Self::Issue => "Issue",
            Self::MergeRequest => "MergeRequest",
            Self::WorkItem => "WorkItem",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "Issue" => Some(Self::Issue),
            "MergeRequest" => Some(Self::MergeRequest),
            "WorkItem" => Some(Self::WorkItem),
            _ => None,
        }
    }

    /// The REST collection of the item (a project work item is read through the issues routes).
    pub fn collection(self) -> &'static str {
        match self {
            Self::Issue | Self::WorkItem => "issues",
            Self::MergeRequest => "merge_requests",
        }
    }
}

/// An item: its global id (so a moved item keeps its thread), or a commit of a project.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ThreadRef {
    Item { kind: ItemType, id: u64 },
    Commit { project: u64, sha: String },
}

/// The discussion of a note whose discussion GitLab did not name.
pub const UNKNOWN_DISCUSSION: &str = "unknown";

fn number(s: &str) -> Option<u64> {
    (!s.is_empty() && s.len() <= 19 && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

fn is_sha(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_discussion(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl fmt::Display for ThreadRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Item { kind, id } => write!(f, "{}:{id}", kind.name()),
            Self::Commit { project, sha } => write!(f, "Commit:{project}:{sha}"),
        }
    }
}

impl ThreadRef {
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.split(':');
        let t = Self::take(&mut parts)?;
        parts.next().is_none().then_some(t)
    }

    fn take<'a>(parts: &mut impl Iterator<Item = &'a str>) -> Option<Self> {
        let first = parts.next()?;
        if first == "Commit" {
            let project = number(parts.next()?)?;
            let sha = parts.next().filter(|s| is_sha(s))?.to_owned();
            return Some(Self::Commit { project, sha });
        }
        let kind = ItemType::from_name(first)?;
        let id = number(parts.next()?)?;
        Some(Self::Item { kind, id })
    }
}

/// The item itself (its description), or one note in one discussion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRef {
    pub thread: ThreadRef,
    pub note: Option<(u64, String)>,
}

impl MessageRef {
    pub fn item(thread: ThreadRef) -> Self {
        Self { thread, note: None }
    }

    pub fn note(thread: ThreadRef, id: u64, discussion: &str) -> Self {
        Self {
            thread,
            note: Some((id, discussion.to_owned())),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.split(':');
        let thread = ThreadRef::take(&mut parts)?;
        let note = match parts.next() {
            None => None,
            Some("note") => {
                let id = number(parts.next()?)?;
                let discussion = parts.next().filter(|d| is_discussion(d))?;
                Some((id, discussion.to_owned()))
            }
            Some(_) => return None,
        };
        parts.next().is_none().then_some(Self { thread, note })
    }
}

impl fmt::Display for MessageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.note {
            None => write!(f, "{}", self.thread),
            Some((id, d)) => write!(f, "{}:note:{id}:{d}", self.thread),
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
            "Issue:12",
            "MergeRequest:7",
            "WorkItem:3",
            "Commit:5:0123456789abcdef",
            "Issue:12:note:99:6a9c1750b37d513a43987b574953fceb50b03ce7",
            "Commit:5:0123456789abcdef:note:4:abc",
        ] {
            assert_eq!(MessageRef::parse(s).unwrap().to_string(), s);
        }
    }

    #[test]
    fn a_reference_that_could_steer_a_path_is_refused() {
        for s in [
            "",
            "Issue:",
            "Issue:12/..",
            "Epic:3",
            "Issue:-1",
            "Issue:12:note:1:../../x",
            "Issue:12:note:1:a?b=1",
            "Issue:12:note:x:abc",
            "Commit:5:HEAD",
            "Commit:5:../x",
            "Issue:12:extra",
            "Issue:12:note:1:abc:more",
        ] {
            assert!(MessageRef::parse(s).is_none(), "{s}");
        }
        assert!(ThreadRef::parse("Issue:12:note:1:abc").is_none());
    }
}
