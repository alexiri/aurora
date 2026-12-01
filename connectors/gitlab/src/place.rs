//! Where a tag was made, in the neutral terms the core tells the agent (docs/26 §Receiving,
//! C-1235): the project, the item with the numbers the REST API takes, the note and its
//! discussion and, for a comment on code, the file and line. Everything comes from the to-do
//! list answer and the reads a tag needs anyway, all with the agent's own token.

use aurora_protocol::connector::{
    CodePosition, ItemKind, LinePoint, Location, LocationContainer, LocationId, LocationItem,
    PositionKind,
};
use serde::Deserialize;
use serde_json::Value;

use crate::integ::Route;
use crate::refs::{ItemType, UNKNOWN_DISCUSSION};

/// How many characters of a commit's sha people use.
const SHORT_SHA: usize = 8;

/// A diff position (docs.gitlab.com/api/discussions/#create-a-new-thread-in-the-merge-request-diff;
/// the shapes seen on CE 19.5.9 are in docs/26).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Position {
    base_sha: Option<String>,
    start_sha: Option<String>,
    head_sha: Option<String>,
    old_path: Option<String>,
    new_path: Option<String>,
    position_type: Option<String>,
    old_line: Option<u32>,
    new_line: Option<u32>,
    line_range: Option<LineRange>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LineRange {
    start: Option<RangeEnd>,
    end: Option<RangeEnd>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RangeEnd {
    /// `<sha1 of the path>_<old line>_<new line>`.
    line_code: Option<String>,
    /// `new` (an added line), `old` (a removed one) or none (unchanged).
    #[serde(rename = "type")]
    kind: Option<String>,
    old_line: Option<u32>,
    new_line: Option<u32>,
}

/// One end of a range. CE 19.5.9 sends only `line_code` and `type`; the line code carries a
/// number for both sides even for an added or removed line, so `type` says which one counts.
fn end(e: &RangeEnd) -> Option<LinePoint> {
    if e.old_line.is_some() || e.new_line.is_some() {
        return Some(LinePoint {
            old: e.old_line,
            new: e.new_line,
        });
    }
    let mut parts = e.line_code.as_deref()?.rsplit('_');
    let new: u32 = parts.next()?.parse().ok()?;
    let old: u32 = parts.next()?.parse().ok()?;
    Some(match e.kind.as_deref() {
        Some("new") => LinePoint {
            old: None,
            new: Some(new),
        },
        Some("old") => LinePoint {
            old: Some(old),
            new: None,
        },
        _ => LinePoint {
            old: Some(old),
            new: Some(new),
        },
    })
}

/// GitLab's `position` as a neutral one; `None` when it is not one. `newest` is the merge
/// request's newest commit: GitLab moves the positions it can to it, and leaves a comment whose
/// lines have changed since on the diff it was made on (CE 19.5.9).
pub fn code(position: &Value, newest: Option<&str>) -> Option<CodePosition> {
    let p: Position = serde_json::from_value(position.clone()).ok()?;
    if p.old_path.is_none() && p.new_path.is_none() {
        return None;
    }
    let line = (p.old_line.is_some() || p.new_line.is_some()).then_some(LinePoint {
        old: p.old_line,
        new: p.new_line,
    });
    let range = p.line_range.as_ref();
    let first = range.and_then(|r| r.start.as_ref()).and_then(end);
    let last = range.and_then(|r| r.end.as_ref()).and_then(end);
    let line = last.or(line);
    let outdated = newest
        .zip(p.head_sha.as_deref())
        .map(|(now, made_on)| now != made_on);
    Some(CodePosition {
        content: p
            .position_type
            .as_deref()
            .and_then(|t| PositionKind::from_wire(t).ok()),
        old_path: p.old_path,
        new_path: p.new_path,
        line,
        first_line: first.filter(|f| Some(*f) != line),
        base_sha: p.base_sha,
        start_sha: p.start_sha,
        head_sha: p.head_sha,
        outdated,
    })
}

/// The comment a tag is in.
#[derive(Debug, Default, Clone)]
pub struct NotePlace {
    pub id: u64,
    pub discussion: String,
    pub reply: Option<bool>,
    pub internal: bool,
    pub code: Option<CodePosition>,
}

/// What is known of the tagged item, from the to-do.
#[derive(Debug, Default, Clone)]
pub struct ItemFacts {
    pub project_path: Option<String>,
    pub project_name: Option<String>,
    pub title: String,
    pub url: String,
    pub state: Option<String>,
    pub draft: Option<bool>,
    pub source_branch: Option<String>,
    pub target_branch: Option<String>,
    /// A merge request's newest commit.
    pub head_sha: Option<String>,
}

fn id(name: &str, value: impl ToString) -> LocationId {
    LocationId {
        name: name.to_owned(),
        value: value.to_string(),
    }
}

/// The location of a tag on the item at `route` of `project`: in `note`, else in the item's
/// description or on the item itself. `message_url` is what the to-do points at.
pub fn location(
    project: u64,
    route: &Route,
    kind: &ItemKind,
    facts: &ItemFacts,
    note: Option<&NotePlace>,
    message_url: &str,
) -> Location {
    // The ids under the names the agent's GitLab tools take.
    let mut ids = vec![id("project", project)];
    let label = match route {
        Route::Item { kind, iid } => {
            ids.push(id("iid", iid));
            let sigil = match kind {
                ItemType::MergeRequest => '!',
                ItemType::Issue | ItemType::WorkItem => '#',
            };
            format!("{sigil}{iid}")
        }
        Route::Commit { sha } => {
            ids.push(id("sha", sha));
            sha.chars().take(SHORT_SHA).collect()
        }
    };
    let discussion = note
        .map(|n| n.discussion.as_str())
        .filter(|d| !d.is_empty() && *d != UNKNOWN_DISCUSSION);
    if let Some(d) = discussion {
        ids.push(id("discussion_id", d));
    }
    if let Some(n) = note {
        ids.push(id("note_id", n.id));
    }
    let url = Some(message_url)
        .filter(|u| !u.is_empty())
        .unwrap_or(&facts.url)
        .to_owned();
    Location {
        url: Some(url),
        container: Some(LocationContainer {
            key: facts.project_path.clone(),
            name: facts.project_name.clone(),
            team: None,
        }),
        item: Some(LocationItem {
            kind: Some(kind.clone()),
            type_name: None,
            label: Some(label),
            title: Some(facts.title.clone()),
            url: Some(facts.url.clone()),
            state: facts.state.clone(),
            draft: facts.draft,
            source_branch: facts.source_branch.clone(),
            target_branch: facts.target_branch.clone(),
            head_sha: facts.head_sha.clone(),
        }),
        discussion_ref: discussion.map(str::to_owned),
        reply: note.and_then(|n| n.reply),
        audience: note
            .filter(|n| n.internal)
            .map(|_| "internal note".to_owned()),
        code: note.and_then(|n| n.code.clone()),
        ids,
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn point(old: Option<u32>, new: Option<u32>) -> LinePoint {
        LinePoint { old, new }
    }

    /// The shapes recorded from CE 19.5.9 (docs/26 §Receiving).
    #[test]
    fn the_positions_gitlab_ce_sends() {
        let shas = json!({"base_sha": "aaaa1111", "start_sha": "bbbb2222", "head_sha": "cccc3333",
            "old_path": "src/[id]/a file.txt", "new_path": "src/[id]/a file.txt"});
        let at = |extra: Value| {
            let mut v = shas.clone();
            for (k, x) in extra.as_object().unwrap() {
                v[k] = x.clone();
            }
            code(&v, Some("cccc3333")).unwrap()
        };
        let added = at(
            json!({"position_type": "text", "old_line": null, "new_line": 5,
            "line_range": null}),
        );
        assert_eq!(added.line, Some(point(None, Some(5))));
        assert_eq!(added.first_line, None);
        assert_eq!(added.outdated, Some(false));
        let removed = at(json!({"position_type": "text", "old_line": 5, "new_line": null}));
        assert_eq!(removed.line, Some(point(Some(5), None)));
        let same = at(json!({"position_type": "text", "old_line": 7, "new_line": 7}));
        assert_eq!(same.line, Some(point(Some(7), Some(7))));
        let range = at(
            json!({"position_type": "text", "old_line": null, "new_line": 23,
            "line_range": {"start": {"line_code": "6d42_21_21", "type": "new"},
                           "end": {"line_code": "6d42_21_23", "type": "new"}}}),
        );
        assert_eq!(range.first_line, Some(point(None, Some(21))));
        assert_eq!(range.line, Some(point(None, Some(23))));
        let mixed = at(
            json!({"position_type": "text", "old_line": 22, "new_line": 25,
            "line_range": {"start": {"line_code": "6d42_9_12", "type": "old"},
                           "end": {"line_code": "6d42_22_25", "type": null}}}),
        );
        assert_eq!(mixed.first_line, Some(point(Some(9), None)));
        assert_eq!(mixed.line, Some(point(Some(22), Some(25))));
        let file = at(json!({"position_type": "file"}));
        assert_eq!((file.content, file.line), (Some(PositionKind::File), None));
        let later = code(&shas, Some("dddd4444")).unwrap();
        assert_eq!(later.outdated, Some(true));
        assert_eq!(code(&shas, None).unwrap().outdated, None);
        for junk in [json!(null), json!("x"), json!({"new_line": 3}), json!([1])] {
            assert!(code(&junk, None).is_none(), "{junk}");
        }
    }
}
