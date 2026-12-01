//! The to-do list of an agent's account (docs/26 §Receiving): the wire shape, the action table
//! and the direct-tag check. Pure: everything that reads GitLab is in `poll`.

use aurora_protocol::connector::AddressReason;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct User {
    pub id: u64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub bot: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Project {
    pub id: u64,
    #[serde(default)]
    pub path_with_namespace: String,
    #[serde(default)]
    pub visibility: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Target {
    /// A number for an item, the sha for a commit.
    #[serde(default)]
    pub id: Value,
    #[serde(default)]
    pub iid: Option<u64>,
    #[serde(default)]
    pub project_id: Option<u64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// When the item last changed.
    #[serde(default)]
    pub updated_at: String,
    /// A commit's message.
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub web_url: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    /// A merge request's: draft, branches and newest commit.
    #[serde(default)]
    pub draft: Option<bool>,
    #[serde(default)]
    pub source_branch: Option<String>,
    #[serde(default)]
    pub target_branch: Option<String>,
    #[serde(default)]
    pub sha: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Todo {
    pub id: u64,
    #[serde(default)]
    pub action_name: String,
    #[serde(default)]
    pub author: Option<User>,
    #[serde(default)]
    pub project: Option<Project>,
    #[serde(default)]
    pub target_type: String,
    #[serde(default)]
    pub target: Option<Target>,
    #[serde(default)]
    pub target_url: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub created_at: String,
    /// Later than `created_at` when GitLab put the to-do back to pending.
    #[serde(default)]
    pub updated_at: String,
}

/// What a to-do becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `message.posted` with `bot_mentioned`.
    Mention,
    /// `item.addressed`.
    Addressed(AddressReason),
    /// No event: marked done.
    Ignore,
}

/// The action table of docs/26 §Receiving.
pub fn action(action_name: &str) -> Action {
    match action_name {
        "mentioned" | "directly_addressed" => Action::Mention,
        "assigned" => Action::Addressed(AddressReason::Assigned),
        "review_requested" => Action::Addressed(AddressReason::ReviewRequested),
        "approval_required" | "added_approver" => {
            Action::Addressed(AddressReason::ApprovalRequested)
        }
        "review_submitted" | "review_approved" | "review_changes_requested" => {
            Action::Addressed(AddressReason::ReviewSubmitted)
        }
        _ => Action::Ignore,
    }
}

/// The note a `target_url` names (`…#note_<id>`).
pub fn note_id(target_url: &str) -> Option<u64> {
    let (_, fragment) = target_url.rsplit_once('#')?;
    fragment.strip_prefix("note_")?.parse().ok()
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_row_of_the_action_table() {
        use AddressReason as A;
        for (name, want) in [
            ("mentioned", Action::Mention),
            ("directly_addressed", Action::Mention),
            ("assigned", Action::Addressed(A::Assigned)),
            ("review_requested", Action::Addressed(A::ReviewRequested)),
            ("approval_required", Action::Addressed(A::ApprovalRequested)),
            ("added_approver", Action::Addressed(A::ApprovalRequested)),
            ("review_submitted", Action::Addressed(A::ReviewSubmitted)),
            ("review_approved", Action::Addressed(A::ReviewSubmitted)),
            (
                "review_changes_requested",
                Action::Addressed(A::ReviewSubmitted),
            ),
            ("build_failed", Action::Ignore),
            ("unmergeable", Action::Ignore),
            ("merge_train_removed", Action::Ignore),
            ("marked", Action::Ignore),
            ("member_access_requested", Action::Ignore),
            ("ssh_key_expired", Action::Ignore),
            ("duo_pro_access_granted", Action::Ignore),
            ("something_new", Action::Ignore),
        ] {
            assert_eq!(action(name), want, "{name}");
        }
    }

    #[test]
    fn the_note_of_a_target_url() {
        assert_eq!(note_id("https://h/g/p/-/issues/1#note_42"), Some(42));
        assert_eq!(note_id("https://h/g/p/-/issues/1"), None);
        assert_eq!(note_id("https://h/g/p/-/issues/1#note_x"), None);
    }
}
