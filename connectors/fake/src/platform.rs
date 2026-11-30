//! In-memory platform simulation: users, spaces, threads, DMs, bots, messages,
//! reactions and failure injection.

use std::collections::{BTreeMap, BTreeSet};

use aurora_channels::Card;
use aurora_protocol::connector::{Space, SpaceKind};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FakeUser {
    #[serde(rename = "ref")]
    pub reference: String,
    pub display_name: String,
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub email_verified: bool,
    #[serde(default)]
    pub is_bot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FakeSpace {
    #[serde(rename = "ref")]
    pub reference: String,
    /// `dm`, `group_dm`, `channel` or `private`.
    pub kind: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub members: BTreeSet<String>,
    /// (C-1226) The count the platform reports, whatever `members` holds; unset =
    /// [`DEFAULT_MEMBER_COUNT`] (`POST /fake/spaces`).
    #[serde(default)]
    pub member_count: Option<u32>,
    /// (C-1226) Report no count at all (a platform that cannot be asked).
    #[serde(default)]
    pub omit_member_count: bool,
}

/// The member count of a space nobody configured one for.
pub const DEFAULT_MEMBER_COUNT: u32 = 3;

impl FakeSpace {
    /// The count this space reports: none for a direct message (as a real platform) or when
    /// switched off.
    #[must_use]
    pub fn reported_member_count(&self) -> Option<u32> {
        (self.kind != "dm" && !self.omit_member_count)
            .then(|| self.member_count.unwrap_or(DEFAULT_MEMBER_COUNT))
    }

    /// The space as events, `spaces.list` and `space.info` carry it.
    #[must_use]
    pub fn wire(&self) -> Space {
        Space {
            reference: self.reference.clone(),
            kind: SpaceKind::from_wire(&self.kind).unwrap_or(SpaceKind::Channel),
            label: self.label.clone(),
            member_count: self.reported_member_count(),
        }
    }
}

/// A message as the platform shows it (what tests read back).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PostedMessage {
    pub message_ref: String,
    pub space_ref: String,
    pub thread_ref: String,
    pub author_ref: String,
    /// Platform-markup text after conversion, broadcast defusing and card fallback.
    pub text: String,
    pub card: Option<Card>,
    pub ephemeral_to: Option<String>,
    pub op_marker: Option<String>,
    pub files: Vec<String>,
    pub deleted: bool,
    pub reactions: Vec<(String, String)>,
    pub at: String,
    /// (C-1181) The message this post replies to, when the core set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// (`open_spaces` mode) Who may see the comment (`{"type", "value"}`): a group or a project
    /// role. `None` is everybody who sees the item. A reply takes the visibility of what it
    /// answers when it is created, and an edit keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<serde_json::Value>,
}

/// (`open_spaces` mode) An issue or merge request. Its description is a message whose
/// `message_ref` is the item's ref, in the item's thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FakeItem {
    #[serde(rename = "ref")]
    pub reference: String,
    pub space_ref: String,
    #[serde(default = "issue")]
    pub kind: String,
    pub title: String,
    pub url: String,
}

fn issue() -> String {
    "issue".into()
}

/// (`open_spaces` mode) A personal access token of an agent's account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountToken {
    pub user_ref: String,
    pub expires_at: Option<String>,
}

/// Failure injection switches (`POST /fake/failures`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failures {
    /// Every op answers `credential_dead`.
    #[serde(default)]
    pub dead_credentials: bool,
    /// The next N ops answer `rate_limited`.
    #[serde(default)]
    pub rate_limit_next: u32,
    #[serde(default)]
    pub rate_limit_retry_after_secs: Option<u32>,
    /// The next N `message.post` ops take effect but their result never leaves
    /// (the lease lapses; the core re-claims with `maybe_sent`).
    #[serde(default)]
    pub lose_results: u32,
    /// The next N ops answer `unavailable`.
    #[serde(default)]
    pub unavailable_next: u32,
}

/// A file hosted by the simulated platform (what `file.fetch` downloads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeFile {
    pub name: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct Platform {
    /// Inbound files by platform file ref.
    pub files: BTreeMap<String, FakeFile>,
    /// Bytes of files attached to posted messages, by `(message_ref, file name)`.
    pub attachments: BTreeMap<(String, String), Vec<u8>>,
    pub users: BTreeMap<String, FakeUser>,
    pub spaces: BTreeMap<String, FakeSpace>,
    pub messages: Vec<PostedMessage>,
    pub failures: Failures,
    pub counter: u64,
    /// Threads currently showing the working status (`status.set`, FIX-158): `space|thread`.
    pub working: BTreeSet<String>,
    /// (P4-UTOK) Personal access tokens by value → the user they belong to
    /// (`POST /fake/person-tokens`). Never listed back.
    pub person_tokens: BTreeMap<String, String>,
    /// (`open_spaces` mode) Items by ref.
    pub items: BTreeMap<String, FakeItem>,
    /// (`open_spaces` mode) Account tokens by value. Never listed back.
    pub account_tokens: BTreeMap<String, AccountToken>,
    /// (`open_spaces` mode) Tags the platform holds until a poll reads them: `(event id, kind,
    /// payload)`. A tag leaves the list only once the core answered `accepted` or `duplicate`.
    pub pending_tags: Vec<(String, String, serde_json::Value)>,
    /// How many polls ran (a doorbell only causes one).
    pub polls: u64,
}

impl Platform {
    pub fn next_id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}{}", self.counter)
    }

    pub fn upsert_user(&mut self, mut u: FakeUser) {
        if u.handle.is_empty() {
            u.handle = u.reference.to_lowercase();
        }
        self.users.insert(u.reference.clone(), u);
    }

    pub fn upsert_space(&mut self, s: FakeSpace) {
        self.spaces.insert(s.reference.clone(), s);
    }

    /// The DM space between `user_ref` and any bot (created on demand).
    pub fn dm_with(&mut self, user_ref: &str) -> String {
        let r = format!("dm-{user_ref}");
        self.spaces.entry(r.clone()).or_insert_with(|| FakeSpace {
            reference: r.clone(),
            kind: "dm".into(),
            label: String::new(),
            members: BTreeSet::from([user_ref.to_owned()]),
            member_count: None,
            omit_member_count: false,
        });
        r
    }

    pub fn is_bot(&self, user_ref: &str) -> bool {
        self.users.get(user_ref).is_some_and(|u| u.is_bot)
    }

    pub fn find(&mut self, message_ref: &str) -> Option<&mut PostedMessage> {
        self.messages
            .iter_mut()
            .find(|m| m.message_ref == message_ref)
    }
}

/// Neutral markup -> fake platform markup. Platform broadcast syntax typed by
/// anyone is defused (zero-width space); only the neutral `<@here>` token
/// (which only the core emits) becomes a live `@here`.
pub fn to_platform_text(neutral: &str, p: &Platform) -> String {
    const HERE: char = '\u{E000}';
    let mut s = neutral.replace("<@here>", &HERE.to_string());
    for word in ["@channel", "@all", "@here"] {
        let defused = format!("@\u{200b}{}", &word[1..]);
        s = s.replace(word, &defused);
    }
    s = s.replace(HERE, "@here");
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(start) = rest.find("<") {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let Some(end) = tail.find('>') else {
            out.push_str(tail);
            rest = "";
            break;
        };
        let token = &tail[1..end];
        if let Some(r) = token.strip_prefix("@user:").or(token.strip_prefix("@bot:")) {
            let handle = p.users.get(r).map_or(r, |u| u.handle.as_str());
            out.push('@');
            out.push_str(handle);
        } else if let Some(r) = token.strip_prefix("#space:") {
            let label = p.spaces.get(r).map_or(r, |s| s.label.as_str());
            out.push('#');
            out.push_str(label);
        } else {
            out.push_str(&tail[..=end]);
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}
