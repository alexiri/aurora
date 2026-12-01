//! Where a tag was made, in the neutral terms the core tells the agent (docs/27 §Receiving,
//! C-1235): the project, the issue and the comment. Everything comes from the search answer
//! that found the tag, read with the agent's own token.

use aurora_protocol::connector::{ItemKind, Location, LocationContainer, LocationId, LocationItem};

use crate::inbound;
use crate::model::{Issue, Named, Visibility};

/// The issue's page.
pub fn issue_url(server: &str, key: &str) -> String {
    format!("{server}/browse/{key}")
}

/// The comment's own address on that page.
pub fn comment_url(server: &str, key: &str, comment: u64) -> String {
    format!(
        "{}?focusedCommentId={comment}&page=com.atlassian.jira.plugin.system.issuetabpanels:\
         comment-tabpanel#comment-{comment}",
        issue_url(server, key)
    )
}

/// A comment a tag is in.
pub struct CommentPlace<'a> {
    pub id: u64,
    pub visibility: Option<&'a Visibility>,
}

fn named(n: Option<&Named>) -> Option<String> {
    n.map(|n| n.name.clone()).filter(|n| !n.is_empty())
}

fn id(name: &str, value: impl ToString) -> LocationId {
    LocationId {
        name: name.to_owned(),
        value: value.to_string(),
    }
}

/// The location of a tag in `comment`, else in the issue's description or on the issue itself.
pub fn location(server: &str, issue: &Issue, comment: Option<CommentPlace<'_>>) -> Location {
    let f = &issue.fields;
    let key = Some(issue.key.clone()).filter(|k| !k.is_empty());
    let project = f.project.as_ref();
    let page = key.as_deref().map(|k| issue_url(server, k));
    // The ids under the names the agent's Jira tools take.
    let mut ids = Vec::new();
    if let Some(k) = &key {
        ids.push(id("issueIdOrKey", k));
    }
    if let Some(p) = project.filter(|p| !p.key.is_empty()) {
        ids.push(id("projectIdOrKey", &p.key));
    }
    if let Some(c) = &comment {
        ids.push(id("comment_id", c.id));
    }
    let url = match (&comment, key.as_deref()) {
        (Some(c), Some(k)) => Some(comment_url(server, k, c.id)),
        _ => page.clone(),
    };
    Location {
        url,
        container: project.map(|p| LocationContainer {
            key: Some(p.key.clone()),
            name: Some(p.name.clone()),
            team: None,
        }),
        item: Some(LocationItem {
            kind: Some(ItemKind::Issue),
            type_name: named(f.issuetype.as_ref()),
            label: key,
            title: Some(inbound::title(f.summary.as_deref())),
            url: page,
            state: named(f.status.as_ref()),
            ..LocationItem::default()
        }),
        audience: comment
            .and_then(|c| c.visibility)
            .map(|v| format!("restricted to {} {}", v.kind, v.value)),
        ids,
        ..Location::default()
    }
}
