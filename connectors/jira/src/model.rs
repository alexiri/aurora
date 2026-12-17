//! The parts of Jira's answers the connector reads
//! (docs.atlassian.com/software/jira/docs/api/REST/9.17.0/).

use chrono::{DateTime, Utc};
use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct User {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub key: String,
    #[serde(default, rename = "displayName")]
    pub display_name: String,
    #[serde(default, rename = "timeZone")]
    pub time_zone: Option<String>,
    #[serde(default)]
    pub active: Option<bool>,
}

impl User {
    /// Whether this is the account `own`: when both name a key, the key (a renamed account's old
    /// name may be given to another user); else the name (Jira's names ignore case).
    pub fn is(&self, own: &User) -> bool {
        if !self.key.is_empty() && !own.key.is_empty() {
            return self.key == own.key;
        }
        self.name.eq_ignore_ascii_case(&own.name)
    }

    pub fn shown(&self) -> &str {
        if self.display_name.is_empty() {
            &self.name
        } else {
            &self.display_name
        }
    }
}

/// Who may read a comment: a group or a project role.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Visibility {
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Property {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub value: serde_json::Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Comment {
    pub id: String,
    #[serde(default)]
    pub author: Option<User>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub updated: String,
    /// Who last wrote the body.
    #[serde(default, rename = "updateAuthor")]
    pub update_author: Option<User>,
    #[serde(default)]
    pub visibility: Option<Visibility>,
    #[serde(default)]
    pub properties: Vec<Property>,
}

impl Comment {
    pub fn number(&self) -> Option<u64> {
        self.id.parse().ok()
    }

    pub fn by(&self, own: &User) -> bool {
        self.author.as_ref().is_some_and(|a| a.is(own))
    }

    /// Who the words are: Jira lets people with *Edit all comments* rewrite anyone's, so a
    /// comment that was edited (or that names another last writer) speaks for that writer,
    /// never for whoever first wrote it. `None`: edited, and Jira does not say by whom.
    pub fn speaker(&self) -> Option<&User> {
        let edited = match (time(&self.created), time(&self.updated)) {
            (Some(created), Some(updated)) => updated != created,
            // Times that cannot be compared are no proof it was left as written.
            _ => true,
        };
        let other = self
            .update_author
            .as_ref()
            .is_some_and(|u| self.author.as_ref().is_none_or(|a| !u.is(a)));
        if edited || other {
            self.update_author.as_ref()
        } else {
            self.author.as_ref()
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct CommentPage {
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub comments: Vec<Comment>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectRef {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub name: String,
}

/// Something Jira names: an issue type, a status.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Named {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Attachment {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default, rename = "mimeType")]
    pub mime_type: String,
    /// The download address.
    #[serde(default)]
    pub content: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Fields {
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub creator: Option<User>,
    #[serde(default)]
    pub reporter: Option<User>,
    #[serde(default)]
    pub assignee: Option<User>,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub project: Option<ProjectRef>,
    #[serde(default)]
    pub issuetype: Option<Named>,
    #[serde(default)]
    pub status: Option<Named>,
    #[serde(default)]
    pub attachment: Vec<Attachment>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ChangeItem {
    #[serde(default)]
    pub field: String,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default, rename = "fromString")]
    pub from_string: Option<String>,
    #[serde(default, rename = "toString")]
    pub to_string_value: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct History {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub author: Option<User>,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub items: Vec<ChangeItem>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Changelog {
    /// How many entries there are; absent when no changelog was answered.
    #[serde(default)]
    pub total: Option<usize>,
    #[serde(default)]
    pub histories: Vec<History>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Issue {
    pub id: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub fields: Fields,
    #[serde(default)]
    pub changelog: Changelog,
}

#[derive(Debug, Default, Deserialize)]
pub struct SearchPage {
    #[serde(default)]
    pub total: usize,
    #[serde(default)]
    pub issues: Vec<serde_json::Value>,
}

/// Jira writes `2026-11-28T22:52:19.885+0000` on issues and comments, RFC 3339 on tokens.
pub fn time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f%z")
        .or_else(|_| DateTime::parse_from_rfc3339(s))
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// A time as the neutral contract writes it.
pub fn rfc3339(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn both_of_jiras_time_formats_are_read() {
        for s in [
            "2026-11-28T22:52:19.885+0000",
            "2026-11-28T23:52:19.885+0100",
            "2026-11-28T22:52:19.885+00:00",
        ] {
            assert_eq!(rfc3339(time(s).unwrap()), "2026-11-28T22:52:19.885Z", "{s}");
        }
        assert!(time("yesterday").is_none());
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    fn user(name: &str, key: &str) -> User {
        User {
            name: name.into(),
            key: key.into(),
            display_name: String::new(),
            time_zone: None,
            active: None,
        }
    }

    /// After a rename Jira may give the old name to another user: with keys on both sides only
    /// the key says who it is.
    #[test]
    fn keys_decide_when_both_sides_have_one() {
        let me = user("nm", "JIRAUSER1");
        assert!(!user("nm", "JIRAUSER2").is(&me), "same name, other key");
        assert!(user("renamed", "JIRAUSER1").is(&me), "same key, other name");
        assert!(user("NM", "").is(&me), "no key: the name, ignoring case");
        assert!(!user("other", "").is(&me));
    }
}
