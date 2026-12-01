//! Reading an item's notes through its discussions: the only list that names each note's
//! discussion, which a reply and the core's message refs need (docs/26 §Receiving, §History).

use serde::Deserialize;

use crate::api::{R, Session};
use crate::integ::{Location, parse};
use crate::todos::User;

/// Notes per page and the most pages one read goes through.
const PER_PAGE: &str = "100";
const MAX_PAGES: u32 = 20;

#[derive(Debug, Clone, Deserialize)]
pub struct Note {
    pub id: u64,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub author: User,
    #[serde(default)]
    pub created_at: String,
    /// When it was last edited (or otherwise changed).
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub system: bool,
    /// An internal note (GitLab also calls it confidential): not everyone who reads the item
    /// may read it.
    #[serde(default)]
    pub internal: bool,
    #[serde(default)]
    pub confidential: bool,
    /// `DiffNote`, `DiscussionNote`, `LegacyDiffNote` (a commit comment made through the
    /// commit comments route) or none.
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// Where in a diff the note is, as GitLab sends it ([`crate::place`] reads it).
    #[serde(default)]
    pub position: Option<serde_json::Value>,
    /// The code changes the note proposes, as GitLab reads them from its text. Absent on a
    /// note that is not on code and on a server that does not say; an empty list says the
    /// note has none (a fence on a removed line is not one).
    #[serde(default)]
    pub suggestions: Option<serde_json::Value>,
}

/// One `suggestions` entry of a diff note (CE 19.5.9, docs/26 §Suggestions).
#[derive(Debug, Clone, Deserialize)]
pub struct ApiSuggestion {
    pub id: u64,
    /// The lines of the new file it replaces.
    #[serde(default)]
    pub from_line: Option<u32>,
    #[serde(default)]
    pub to_line: Option<u32>,
    /// What can be applied now.
    #[serde(default)]
    pub appliable: Option<bool>,
    #[serde(default)]
    pub applied: Option<bool>,
    /// The replacement, with the line break GitLab ends each line with.
    #[serde(default)]
    pub to_content: Option<String>,
}

impl Note {
    pub fn is_internal(&self) -> bool {
        self.internal || self.confidential
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Discussion {
    pub id: String,
    #[serde(default)]
    pub notes: Vec<Note>,
}

/// A note with the discussion it is in.
#[derive(Debug, Clone)]
pub struct Placed {
    pub discussion: String,
    pub note: Note,
    /// The note answers the discussion's first one.
    pub reply: bool,
    /// The position of the discussion: its first note's. Never that of an internal first note
    /// for a note that is not internal.
    pub discussion_position: Option<serde_json::Value>,
}

impl Placed {
    /// The line the note is about: its discussion's, else its own (a reply need not carry one).
    pub fn position(&self) -> Option<&serde_json::Value> {
        self.discussion_position
            .as_ref()
            .or(self.note.position.as_ref())
            .filter(|p| !p.is_null())
    }
}

async fn page(s: &Session<'_>, at: &Location, page: u32) -> R<(Vec<Discussion>, Option<u32>)> {
    let reply = s
        .get_q(
            &format!("{}/discussions", at.path()),
            &[("per_page", PER_PAGE), ("page", &page.to_string())],
        )
        .await?;
    let total = reply.total_pages;
    Ok((parse(reply.body)?, total))
}

fn placed(list: Vec<Discussion>) -> impl Iterator<Item = Placed> {
    list.into_iter().flat_map(|d| {
        let id = d.id;
        let first = d
            .notes
            .first()
            .map(|n| (n.id, n.is_internal(), n.position.clone()));
        d.notes.into_iter().map(move |note| {
            let (opener, opener_internal, position) = first.clone().unwrap_or_default();
            Placed {
                discussion: id.clone(),
                reply: note.id != opener,
                discussion_position: position.filter(|_| !opener_internal || note.is_internal()),
                note,
            }
        })
    })
}

/// The pages to read after the first, newest first, at most [`MAX_PAGES`] reads in all.
fn later_pages(total: Option<u32>) -> impl Iterator<Item = u32> {
    let total = total.unwrap_or(1);
    (2..=total).rev().take(MAX_PAGES as usize - 1)
}

/// Searches for a note that did not find it on an item with more discussions than one read
/// goes through.
pub const BEYOND_CAP_METRIC: &str = "aurora_connector_gitlab_discussion_cap_total";

/// The note `id` of the item, looked for in the newest discussions first.
pub async fn find(s: &Session<'_>, at: &Location, id: u64) -> R<Option<Placed>> {
    let (first, total) = page(s, at, 1).await?;
    for n in later_pages(total) {
        let (list, _) = page(s, at, n).await?;
        if let Some(p) = placed(list).find(|p| p.note.id == id) {
            return Ok(Some(p));
        }
    }
    let found = placed(first).find(|p| p.note.id == id);
    if found.is_none() && total.is_some_and(|t| t > MAX_PAGES) {
        metrics::counter!(BEYOND_CAP_METRIC).increment(1);
    }
    Ok(found)
}

/// Every note of the item that a person or the agent wrote, oldest first.
pub async fn all(s: &Session<'_>, at: &Location) -> R<Vec<Placed>> {
    let (first, total) = page(s, at, 1).await?;
    let mut out: Vec<Placed> = placed(first).collect();
    for n in later_pages(total) {
        let (list, _) = page(s, at, n).await?;
        out.extend(placed(list));
    }
    out.retain(|p| !p.note.system);
    out.sort_by(|a, b| {
        (a.note.created_at.as_str(), a.note.id).cmp(&(b.note.created_at.as_str(), b.note.id))
    });
    Ok(out)
}
