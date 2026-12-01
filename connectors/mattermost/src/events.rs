//! Mattermost payloads → neutral inbound events (docs/20 §Transport).
//!
//! Pure mapping: the connector fetches the channel, author, mentioned users
//! and file metadata, then calls these functions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use aurora_protocol::connector::{
    Author, AuthorKind, FileRef, Location, LocationContainer, LocationId, MAX_EVENT_TEXT_CHARS,
    Mention, MentionKind, MessagePosted, Space, SpaceKind,
};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::render::neutralize_tokens;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MmPost {
    pub id: String,
    pub create_at: i64,
    pub update_at: i64,
    pub edit_at: i64,
    pub delete_at: i64,
    pub user_id: String,
    pub channel_id: String,
    pub root_id: String,
    pub message: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub props: Value,
    pub file_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MmChannel {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub display_name: String,
    pub name: String,
    pub team_id: String,
    pub delete_at: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MmTeam {
    /// The team's URL name.
    pub name: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MmUser {
    pub id: String,
    pub username: String,
    pub first_name: String,
    pub last_name: String,
    pub nickname: String,
    pub email: String,
    pub email_verified: bool,
    pub is_bot: bool,
    pub delete_at: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MmFileInfo {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub mime_type: String,
}

/// One WebSocket frame that is an event (`{"event": …, "data": …, "broadcast": …, "seq": …}`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct WsEvent {
    pub event: String,
    pub data: Value,
    pub broadcast: Value,
    pub seq: i64,
}

impl WsEvent {
    pub fn parse(frame: &str) -> Option<Self> {
        let e: WsEvent = serde_json::from_str(frame).ok()?;
        (!e.event.is_empty()).then_some(e)
    }

    /// `data.post` (Mattermost double-encodes it as a JSON string).
    pub fn post(&self) -> Option<MmPost> {
        let raw = self.data.get("post")?;
        match raw {
            Value::String(s) => serde_json::from_str(s).ok(),
            other => serde_json::from_value(other.clone()).ok(),
        }
    }

    pub fn str_field(&self, key: &str) -> Option<&str> {
        self.data.get(key).and_then(Value::as_str)
    }

    /// The user a membership event is about: `data.user_id`, or, in the copy a removed
    /// user receives about themself (`data` then has only `channel_id` and `remover_id`),
    /// the broadcast's `user_id`.
    pub fn member_id(&self) -> Option<&str> {
        self.str_field("user_id").or_else(|| {
            self.broadcast
                .get("user_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
    }

    /// The ordering lane of the event: its channel (post events carry it in the post, membership
    /// events in the broadcast or data); `""` for events that belong to no channel.
    pub fn lane_key(&self) -> String {
        if let Some(p) = self.post()
            && !p.channel_id.is_empty()
        {
            return p.channel_id;
        }
        self.channel_id()
            .or_else(|| self.str_field("channel_id"))
            .unwrap_or("")
            .to_owned()
    }

    pub fn channel_id(&self) -> Option<&str> {
        self.broadcast
            .get("channel_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }
}

/// Mattermost channel type → neutral space kind.
pub fn space_kind(channel_type: &str) -> SpaceKind {
    match channel_type {
        "D" => SpaceKind::Dm,
        "G" => SpaceKind::GroupDm,
        "P" => SpaceKind::Private,
        _ => SpaceKind::Channel,
    }
}

pub fn space(ch: &MmChannel) -> Space {
    let label = match ch.kind.as_str() {
        "D" => String::new(),
        _ if !ch.display_name.is_empty() => ch.display_name.clone(),
        _ => ch.name.clone(),
    };
    Space {
        reference: ch.id.clone(),
        kind: space_kind(&ch.kind),
        label,
        // Added where the count can be read (`Integ::space_of`).
        member_count: None,
    }
}

pub fn display_name(u: &MmUser) -> String {
    if !u.nickname.is_empty() {
        return u.nickname.clone();
    }
    let full = format!("{} {}", u.first_name, u.last_name);
    let full = full.trim();
    if full.is_empty() {
        u.username.clone()
    } else {
        full.to_owned()
    }
}

/// The author block. `email` is whatever Mattermost shows the bot (it only
/// pre-fills the sign-in flow, RFE-001). `email_verified` is `Some(true)` only
/// when the API says so; Mattermost omits the flag when false, and (12.x) for
/// every user other than the caller, so absence means "unknown", never
/// "verified". The core auto-links only on `Some(true)`.
pub fn author(u: &MmUser) -> Author {
    let has_email = !u.email.is_empty();
    Author {
        reference: u.id.clone(),
        kind: if u.is_bot {
            AuthorKind::Bot
        } else {
            AuthorKind::Person
        },
        display_name: display_name(u),
        email: has_email.then(|| u.email.clone()),
        email_verified: (has_email && u.email_verified).then_some(true),
        // (C-1183) The platform username with its sigil: the SSO-username link reads it.
        handle: (!u.username.is_empty()).then(|| format!("@{}", u.username)),
    }
}

static MENTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)@([a-z0-9][a-z0-9._-]*)").unwrap_or_else(|_| unreachable!()));

/// Usernames written as `@name` in `text` (lowercased, trailing `.`/`-` trimmed variants included).
pub fn mentioned_usernames(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in MENTION_RE.captures_iter(text) {
        let name = c[1].to_ascii_lowercase();
        let trimmed = name.trim_end_matches(['.', '-']).to_owned();
        for n in [name, trimmed] {
            if !n.is_empty() && !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

static CHANNEL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"~([A-Za-z0-9][A-Za-z0-9_-]*)").unwrap_or_else(|_| unreachable!())
});

/// Most distinct `~name`s resolved per message (FIX-219): bounds the API calls one post can cause.
pub const MAX_CHANNEL_LOOKUPS: usize = 10;
const MAX_CHANNEL_NAME: usize = 64;

/// `(start of the `~`, name)` of every `~name` in `text` that stands at a word start, with the
/// name lowercased and trailing `-`/`_` trimmed. Strikethrough (`~~x~~`), `a~b` and names over
/// 64 characters are not channel references.
fn channel_refs(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for m in CHANNEL_RE.captures_iter(text) {
        let Some(whole) = m.get(0) else { continue };
        let prev = text[..whole.start()].chars().next_back();
        if prev.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | '~')) {
            continue;
        }
        let raw = &m[1];
        if raw.len() > MAX_CHANNEL_NAME {
            continue;
        }
        let name = raw.trim_end_matches(['-', '_']).to_ascii_lowercase();
        if !name.is_empty() {
            out.push((whole.start(), name));
        }
    }
    out
}

/// The distinct channel names written as `~name` in `text`, at most [`MAX_CHANNEL_LOOKUPS`],
/// in order of appearance.
pub fn mentioned_channel_names(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, n) in channel_refs(text) {
        if out.len() >= MAX_CHANNEL_LOOKUPS {
            break;
        }
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// A handle and label for the core, only when the handle follows the grammar of C-1146.
fn handle_label(handle: String, label: String) -> (Option<String>, Option<String>) {
    if aurora_channels::content::valid_mention_handle(&handle) {
        (Some(handle), (!label.is_empty()).then_some(label))
    } else {
        (None, None)
    }
}

/// The bots of this integration (echo guard, `bot_mentioned`, `addressed_bot_ref`).
#[derive(Debug, Clone, Default)]
pub struct Bots {
    /// `(user id, username)`
    pub list: Vec<(String, String)>,
}

impl Bots {
    pub fn contains(&self, id: &str) -> bool {
        self.list.iter().any(|(i, _)| i == id)
    }
}

/// Rewrites `@name` to neutral mention tokens for the users in `known`
/// (keyed by lowercase username) and collects the mentions.
fn convert_mentions(
    text: &str,
    known: &HashMap<String, MmUser>,
    spaces: &HashMap<String, MmChannel>,
) -> (String, Vec<Mention>) {
    let mut out = String::with_capacity(text.len());
    let mut mentions: Vec<Mention> = Vec::new();
    let mut last = 0;
    for m in MENTION_RE.find_iter(text) {
        // `@` must start a word: `a@b.c` is an email, not a mention.
        let prev = text[..m.start()].chars().next_back();
        if prev.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-')) {
            continue;
        }
        let word = &m.as_str()[1..];
        let lower = word.to_ascii_lowercase();
        let mut cand: &str = &lower;
        let resolved = loop {
            if let Some(u) = known.get(cand) {
                break Some((cand.len(), u));
            }
            match cand.strip_suffix(['.', '-']) {
                Some(shorter) if !shorter.is_empty() => cand = shorter,
                _ => break None,
            }
        };
        if let Some((len, u)) = resolved {
            out.push_str(&text[last..m.start()]);
            let (kind, tag) = if u.is_bot {
                (MentionKind::Bot, "bot")
            } else {
                (MentionKind::User, "user")
            };
            out.push_str(&format!("<@{tag}:{}>", u.id));
            last = m.start() + 1 + len;
            if !mentions.iter().any(|x| x.reference == u.id) {
                let (handle, label) = handle_label(format!("@{}", u.username), display_name(u));
                mentions.push(Mention {
                    kind,
                    reference: u.id.clone(),
                    handle,
                    label,
                });
            }
        } else if matches!(lower.as_str(), "channel" | "all" | "here")
            && !mentions.iter().any(|x| x.reference == lower)
        {
            mentions.push(Mention {
                kind: MentionKind::Broadcast,
                reference: lower,
                handle: None,
                label: None,
            });
        }
    }
    out.push_str(&text[last..]);
    convert_channels(&out, spaces, mentions)
}

/// Second pass over the output of the `@` pass: `~name` for the channels in `spaces` (keyed by
/// lowercase name, already vetted by the integration) becomes `<#space:ID>`. The first pass's
/// tokens hold no `~`, so the two passes never touch each other's ranges.
fn convert_channels(
    text: &str,
    spaces: &HashMap<String, MmChannel>,
    mut mentions: Vec<Mention>,
) -> (String, Vec<Mention>) {
    if spaces.is_empty() {
        return (text.to_owned(), mentions);
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (start, name) in channel_refs(text) {
        let Some(ch) = spaces.get(&name) else {
            continue;
        };
        let label = if ch.display_name.is_empty() {
            ch.name.clone()
        } else {
            ch.display_name.clone()
        };
        let (handle, label) = handle_label(format!("~{}", ch.name), label);
        if handle.is_none() {
            continue; // not a name the agent can write back: leave it as typed
        }
        out.push_str(&text[last..start]);
        out.push_str(&format!("<#space:{}>", ch.id));
        last = start + 1 + name.len();
        if !mentions.iter().any(|x| x.reference == ch.id) {
            mentions.push(Mention {
                kind: MentionKind::Space,
                reference: ch.id.clone(),
                handle,
                label,
            });
        }
    }
    out.push_str(&text[last..]);
    (out, mentions)
}

/// Where a post was written, in the neutral terms the core tells the agent (docs/20 §Where a
/// message was written, C-1235). `server` is the integration's server address; `team` the
/// team's URL name and display name, when the bot may read them.
pub fn location(
    post: &MmPost,
    channel: &MmChannel,
    server: &str,
    team: Option<&MmTeam>,
    team_id: &str,
) -> Location {
    let direct = matches!(channel.kind.as_str(), "D" | "G");
    let some = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    let reply = !post.root_id.is_empty();
    let root = if reply { &post.root_id } else { &post.id };
    let mut ids = vec![
        ("channel_id", post.channel_id.as_str()),
        ("post_id", post.id.as_str()),
        // What an answer in the same thread names as its root.
        ("root_id", root.as_str()),
    ];
    if !direct {
        ids.push(("team_id", team_id));
    }
    // A permalink goes through a team's URL name, for direct messages too.
    let url = team
        .filter(|t| !t.name.is_empty())
        .map(|t| format!("{server}/{}/pl/{}", t.name, post.id));
    let container = LocationContainer {
        // A direct or group message's channel name is made of ids.
        key: some(&channel.name).filter(|_| !direct),
        name: some(&channel.display_name).filter(|_| channel.kind != "D"),
        team: team
            .filter(|_| !direct)
            .and_then(|t| some(&t.display_name).or_else(|| some(&t.name))),
    };
    Location {
        url,
        container: (container != LocationContainer::default()).then_some(container),
        discussion_ref: Some(root.clone()),
        reply: Some(reply),
        ids: ids
            .into_iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(name, value)| LocationId {
                name: name.to_owned(),
                value: value.to_owned(),
            })
            .collect(),
        ..Location::default()
    }
}

/// Builds the `message.posted` payload. `known` maps lowercase usernames to the
/// users resolved from the post text.
pub fn message_posted(
    post: &MmPost,
    channel: &MmChannel,
    author_user: &MmUser,
    files: &[MmFileInfo],
    known: &HashMap<String, MmUser>,
    spaces: &HashMap<String, MmChannel>,
    bots: &Bots,
) -> MessagePosted {
    let escaped = neutralize_tokens(&post.message);
    let (mut text, mentions) = convert_mentions(&escaped, known, spaces);
    if text.chars().count() > MAX_EVENT_TEXT_CHARS {
        text = text.chars().take(MAX_EVENT_TEXT_CHARS).collect();
    }
    let mentioned_bot = mentions
        .iter()
        .find(|m| bots.contains(&m.reference))
        .map(|m| m.reference.clone());
    let dm_bot = (channel.kind == "D")
        .then(|| {
            bots.list
                .iter()
                .find(|(id, _)| channel.name.split("__").any(|p| p == id))
                .map(|(id, _)| id.clone())
        })
        .flatten();
    let space = space(channel);
    MessagePosted {
        space,
        // Added by the integration, which knows the server and the team ([`location`]).
        location: None,
        thread_ref: (!post.root_id.is_empty()).then(|| post.root_id.clone()),
        message_ref: post.id.clone(),
        author: author(author_user),
        text,
        mentions,
        bot_mentioned: mentioned_bot.is_some() || dm_bot.is_some(),
        addressed_bot_ref: mentioned_bot.or(dm_bot).unwrap_or_default(),
        files: files
            .iter()
            .map(|f| FileRef {
                reference: f.id.clone(),
                name: f.name.clone(),
                size: f.size,
                content_type: f.mime_type.clone(),
            })
            .collect(),
    }
}

/// Commands recognised in plain text when slash commands are not registered.
pub const TEXT_COMMANDS: &[&str] = &[
    "help", "agents", "use", "link", "unlink", "bind", "unbind", "approve", "deny",
];

/// `!<command> args` in a DM, `@bot <command> args` in a channel.
pub fn command_from_text(
    text: &str,
    channel_type: &str,
    bot_username: &str,
) -> Option<(String, String)> {
    let t = text.trim();
    let body = if channel_type == "D" {
        t.strip_prefix('!')?
    } else {
        let rest = t.strip_prefix('@')?;
        let name_len = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
        if !rest[..name_len].eq_ignore_ascii_case(bot_username) {
            return None;
        }
        rest[name_len..].trim_start()
    };
    let (name, args) = match body.split_once(char::is_whitespace) {
        Some((n, a)) => (n, a.trim()),
        None => (body, ""),
    };
    let name = name.to_ascii_lowercase();
    TEXT_COMMANDS
        .contains(&name.as_str())
        .then(|| (name, args.to_owned()))
}

/// Deduplicates a catch-up fetch: one entry per post id, no system posts, no
/// deleted posts, oldest first. (Replays across passes are the core's job.)
pub fn dedupe_posts(posts: impl IntoIterator<Item = MmPost>, since_ms: i64) -> Vec<MmPost> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: BTreeMap<(i64, String), MmPost> = BTreeMap::new();
    for p in posts {
        if p.id.is_empty() || !p.kind.is_empty() || p.delete_at > 0 || p.create_at < since_ms {
            continue;
        }
        if seen.insert(p.id.clone()) {
            out.insert((p.create_at, p.id.clone()), p);
        }
    }
    out.into_values().collect()
}

/// Epoch milliseconds → RFC 3339 (UTC).
pub fn rfc3339_ms(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn user(id: &str, name: &str, bot: bool) -> MmUser {
        MmUser {
            id: id.into(),
            username: name.into(),
            first_name: "Al".into(),
            last_name: "Ice".into(),
            email: format!("{name}@example.com"),
            email_verified: true,
            is_bot: bot,
            ..Default::default()
        }
    }

    fn known(us: &[MmUser]) -> HashMap<String, MmUser> {
        us.iter()
            .map(|u| (u.username.to_ascii_lowercase(), u.clone()))
            .collect()
    }

    fn post(text: &str, root: &str) -> MmPost {
        MmPost {
            id: "p1".into(),
            channel_id: "c1".into(),
            user_id: "u1".into(),
            root_id: root.into(),
            message: text.into(),
            create_at: 1_700_000_000_000,
            ..Default::default()
        }
    }

    fn chan(kind: &str, name: &str) -> MmChannel {
        MmChannel {
            id: "c1".into(),
            kind: kind.into(),
            display_name: "General".into(),
            name: name.into(),
            ..Default::default()
        }
    }

    fn bots() -> Bots {
        Bots {
            list: vec![("b1".into(), "daneel".into())],
        }
    }

    fn named_ids(l: &Location) -> Vec<(&str, &str)> {
        l.ids
            .iter()
            .map(|i| (i.name.as_str(), i.value.as_str()))
            .collect()
    }

    /// (C-1235) A channel thread and a direct message each say where they were written.
    #[test]
    fn a_post_says_where_it_was_written() {
        let team = MmTeam {
            name: "core".into(),
            display_name: "Core Team".into(),
        };
        let server = "https://chat.example.org/mm";
        let reply = location(
            &post("@daneel look", "root1"),
            &chan("O", "town-square"),
            server,
            Some(&team),
            "team1",
        );
        assert_eq!(
            reply.url.as_deref(),
            Some("https://chat.example.org/mm/core/pl/p1")
        );
        assert_eq!(
            reply.container,
            Some(LocationContainer {
                key: Some("town-square".into()),
                name: Some("General".into()),
                team: Some("Core Team".into()),
            })
        );
        assert_eq!(
            (reply.reply, reply.discussion_ref.as_deref()),
            (Some(true), Some("root1"))
        );
        assert_eq!(
            named_ids(&reply),
            [
                ("channel_id", "c1"),
                ("post_id", "p1"),
                ("root_id", "root1"),
                ("team_id", "team1")
            ]
        );

        let mut dm = chan("D", "b1__u1");
        dm.display_name = String::new();
        let direct = location(&post("hello", ""), &dm, server, Some(&team), "team1");
        assert_eq!(direct.container, None, "its channel name is made of ids");
        assert_eq!(
            (direct.reply, direct.discussion_ref.as_deref()),
            (Some(false), Some("p1"))
        );
        assert_eq!(
            named_ids(&direct),
            [("channel_id", "c1"), ("post_id", "p1"), ("root_id", "p1")]
        );
        // Without the team's name there is no link; the rest stands.
        let unlinked = location(&post("x", ""), &chan("P", "ops"), server, None, "team1");
        assert_eq!(
            (unlinked.url, unlinked.container.and_then(|c| c.team)),
            (None, None)
        );
    }

    #[test]
    fn channel_types_map_to_space_kinds() {
        assert_eq!(space_kind("D"), SpaceKind::Dm);
        assert_eq!(space_kind("G"), SpaceKind::GroupDm);
        assert_eq!(space_kind("O"), SpaceKind::Channel);
        assert_eq!(space_kind("P"), SpaceKind::Private);
        assert_eq!(space(&chan("D", "a__b")).label, "");
        assert_eq!(space(&chan("O", "general")).label, "General");
    }

    #[test]
    fn channel_message_with_bot_mention() {
        let k = known(&[user("b1", "daneel", true), user("u2", "bob", false)]);
        let m = message_posted(
            &post("hey @daneel and @Bob, @here: summarize.", ""),
            &chan("O", "general"),
            &user("u1", "alice", false),
            &[],
            &k,
            &HashMap::new(),
            &bots(),
        );
        assert_eq!(m.text, "hey <@bot:b1> and <@user:u2>, @here: summarize.");
        assert!(m.bot_mentioned);
        assert_eq!(m.addressed_bot_ref, "b1");
        assert_eq!(m.thread_ref, None);
        assert_eq!(m.space.kind, SpaceKind::Channel);
        assert!(
            m.mentions
                .iter()
                .any(|x| x.kind == MentionKind::Bot && x.reference == "b1")
        );
        assert!(
            m.mentions
                .iter()
                .any(|x| x.kind == MentionKind::User && x.reference == "u2")
        );
        assert!(
            m.mentions
                .iter()
                .any(|x| x.kind == MentionKind::Broadcast && x.reference == "here")
        );
        assert_eq!(m.author.reference, "u1");
        assert_eq!(m.author.kind, AuthorKind::Person);
    }

    #[test]
    fn dm_with_the_bot_is_always_addressed() {
        let m = message_posted(
            &post("hello", ""),
            &chan("D", "b1__u1"),
            &user("u1", "alice", false),
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &bots(),
        );
        assert!(m.bot_mentioned);
        assert_eq!(m.addressed_bot_ref, "b1");
        assert_eq!(m.space.kind, SpaceKind::Dm);
        // A group DM is not addressed unless mentioned.
        let g = message_posted(
            &post("hello", ""),
            &chan("G", "hash"),
            &user("u1", "alice", false),
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &bots(),
        );
        assert!(!g.bot_mentioned);
        assert_eq!(g.addressed_bot_ref, "");
    }

    #[test]
    fn thread_ref_is_the_root_only_for_replies() {
        let c = chan("O", "general");
        let u = user("u1", "alice", false);
        let top = message_posted(
            &post("x", ""),
            &c,
            &u,
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &bots(),
        );
        assert_eq!(top.thread_ref, None);
        let reply = message_posted(
            &post("x", "root1"),
            &c,
            &u,
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &bots(),
        );
        assert_eq!(reply.thread_ref.as_deref(), Some("root1"));
        assert!(!reply.bot_mentioned);
    }

    #[test]
    fn emails_and_unknown_names_are_not_mentions() {
        let k = known(&[user("u2", "bob", false)]);
        let m = message_posted(
            &post("mail me at x@bob.example or @nobody; @bob.", ""),
            &chan("O", "general"),
            &user("u1", "alice", false),
            &[],
            &k,
            &HashMap::new(),
            &bots(),
        );
        assert_eq!(m.text, "mail me at x@bob.example or @nobody; <@user:u2>.");
        assert_eq!(m.mentions.len(), 1);
    }

    #[test]
    fn people_cannot_forge_neutral_tokens() {
        let m = message_posted(
            &post("<@here> <@user:u9> <#space:c9>", ""),
            &chan("O", "general"),
            &user("u1", "alice", false),
            &[],
            &HashMap::new(),
            &HashMap::new(),
            &bots(),
        );
        assert!(!m.text.contains("<@"));
        assert!(!m.text.contains("<#"));
    }

    #[test]
    fn verified_is_only_claimed_with_evidence() {
        let mut u = user("u1", "alice", false);
        let a = author(&u);
        assert_eq!(a.email.as_deref(), Some("alice@example.com"));
        assert_eq!(a.email_verified, Some(true));
        // The API omitted the flag (false, or hidden): the email is only a hint.
        u.email_verified = false;
        let a = author(&u);
        assert_eq!(a.email.as_deref(), Some("alice@example.com"));
        assert_eq!(a.email_verified, None);
        // No visible email: nothing to report, whatever the flag says.
        u.email_verified = true;
        u.email.clear();
        let a = author(&u);
        assert_eq!((a.email, a.email_verified), (None, None));
        u.is_bot = true;
        assert_eq!(author(&u).kind, AuthorKind::Bot);
    }

    #[test]
    fn files_are_mapped() {
        let f = MmFileInfo {
            id: "f1".into(),
            name: "notes.txt".into(),
            size: 10,
            mime_type: "text/plain".into(),
        };
        let m = message_posted(
            &post("see", ""),
            &chan("D", "b1__u1"),
            &user("u1", "alice", false),
            &[f],
            &HashMap::new(),
            &HashMap::new(),
            &bots(),
        );
        assert_eq!(m.files.len(), 1);
        assert_eq!(m.files[0].reference, "f1");
        assert_eq!(m.files[0].content_type, "text/plain");
    }

    #[test]
    fn text_commands() {
        let c = |t, ch| command_from_text(t, ch, "daneel");
        assert_eq!(c("!help", "D"), Some(("help".into(), String::new())));
        assert_eq!(
            c("  !Use research  ", "D"),
            Some(("use".into(), "research".into()))
        );
        assert_eq!(c("!frobnicate", "D"), None);
        assert_eq!(c("help", "D"), None);
        assert_eq!(
            c("@daneel bind research", "O"),
            Some(("bind".into(), "research".into()))
        );
        assert_eq!(
            c("@Daneel approve ABCD1234", "P"),
            Some(("approve".into(), "ABCD1234".into()))
        );
        assert_eq!(c("@someone bind x", "O"), None);
        assert_eq!(c("@daneel what is up", "O"), None);
        assert_eq!(c("!help", "O"), None);
        assert_eq!(c("@daneel", "O"), None);
    }

    #[test]
    fn catch_up_dedup() {
        let mk = |id: &str, at: i64| MmPost {
            id: id.into(),
            create_at: at,
            ..Default::default()
        };
        let mut sys = mk("sys", 5000);
        sys.kind = "system_join_channel".into();
        let mut del = mk("del", 5000);
        del.delete_at = 6000;
        let out = dedupe_posts(
            vec![
                mk("b", 3000),
                mk("a", 2000),
                mk("b", 3000), // the same post listed twice (e.g. two channel passes)
                mk("old", 100),
                sys,
                del,
                mk("", 4000),
            ],
            1000,
        );
        let ids: Vec<&str> = out.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn ws_frames() {
        let frame = r#"{"event":"posted","data":{"channel_type":"O","post":"{\"id\":\"p1\",\"message\":\"hi\",\"channel_id\":\"c1\"}"},"broadcast":{"channel_id":"c1"},"seq":4}"#;
        let e = WsEvent::parse(frame).unwrap();
        assert_eq!(e.event, "posted");
        assert_eq!(e.seq, 4);
        assert_eq!(e.channel_id(), Some("c1"));
        let p = e.post().unwrap();
        assert_eq!(p.id, "p1");
        assert_eq!(p.message, "hi");
        // Replies to our own requests carry no event name.
        assert!(WsEvent::parse(r#"{"status":"OK","seq_reply":1}"#).is_none());
        assert!(WsEvent::parse("garbage").is_none());
    }

    #[test]
    fn removed_user_gets_its_id_from_the_broadcast() {
        // As Mattermost 11.7 sends it to the user who was removed.
        let own = r#"{"event":"user_removed","data":{"channel_id":"c1","remover_id":"r1"},"broadcast":{"user_id":"u1","channel_id":""},"seq":6}"#;
        let e = WsEvent::parse(own).unwrap();
        assert_eq!(e.member_id(), Some("u1"));
        assert_eq!(e.str_field("channel_id"), Some("c1"));
        assert_eq!(e.str_field("remover_id"), Some("r1"));
        // The copy other members get names the user in `data`.
        let other = r#"{"event":"user_removed","data":{"user_id":"u1","channel_id":"c1"},"broadcast":{"channel_id":"c1"},"seq":7}"#;
        assert_eq!(WsEvent::parse(other).unwrap().member_id(), Some("u1"));
    }

    #[test]
    fn timestamps() {
        assert_eq!(rfc3339_ms(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_ms(1_700_000_000_000), "2023-11-14T22:13:20Z");
    }

    fn open(id: &str, name: &str, display: &str) -> MmChannel {
        MmChannel {
            id: id.into(),
            kind: "O".into(),
            display_name: display.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    fn spaces(cs: &[MmChannel]) -> HashMap<String, MmChannel> {
        cs.iter().map(|c| (c.name.clone(), c.clone())).collect()
    }

    fn posted(
        text: &str,
        k: &HashMap<String, MmUser>,
        s: &HashMap<String, MmChannel>,
    ) -> MessagePosted {
        message_posted(
            &post(text, ""),
            &chan("O", "general"),
            &user("u1", "alice", false),
            &[],
            k,
            s,
            &bots(),
        )
    }

    #[test]
    fn user_and_bot_mentions_carry_handle_and_label() {
        let mut jl = user("u2", "jlunadur", false);
        jl.nickname = "José Luna Durán".into();
        let k = known(&[jl, user("b1", "daneel", true)]);
        let m = posted("@jlunadur and @daneel", &k, &HashMap::new());
        assert_eq!(m.text, "<@user:u2> and <@bot:b1>");
        let u = &m.mentions[0];
        assert_eq!(u.handle.as_deref(), Some("@jlunadur"));
        assert_eq!(u.label.as_deref(), Some("José Luna Durán"));
        let b = &m.mentions[1];
        assert_eq!(
            (&b.kind, b.handle.as_deref()),
            (&MentionKind::Bot, Some("@daneel"))
        );
        assert_eq!(b.label.as_deref(), Some("Al Ice"));
    }

    #[test]
    fn a_username_outside_the_handle_grammar_gets_no_handle() {
        let k = known(&[user("u2", "a.b", false)]);
        let m = posted("@a.b", &k, &HashMap::new());
        assert_eq!(m.mentions[0].handle.as_deref(), Some("@a.b"));
        assert_eq!(handle_label("@x\u{e9}".into(), "L".into()), (None, None));
        assert_eq!(
            handle_label(format!("@{}", "a".repeat(65)), "L".into()),
            (None, None)
        );
        assert_eq!(
            handle_label("@ok".into(), String::new()),
            (Some("@ok".into()), None)
        );
    }

    #[test]
    fn a_resolved_channel_becomes_a_space_token() {
        let s = spaces(&[open("c9", "town-square", "Town Square")]);
        let m = posted(
            "see ~town-square, ~Town-Square- and ~town-squares",
            &HashMap::new(),
            &s,
        );
        assert_eq!(m.text, "see <#space:c9>, <#space:c9>- and ~town-squares");
        assert_eq!(m.mentions.len(), 1);
        let c = &m.mentions[0];
        assert_eq!(c.kind, MentionKind::Space);
        assert_eq!(c.reference, "c9");
        assert_eq!(c.handle.as_deref(), Some("~town-square"));
        assert_eq!(c.label.as_deref(), Some("Town Square"));
        assert!(!m.bot_mentioned);
    }

    #[test]
    fn unresolved_and_non_channel_tildes_stay_text() {
        let s = spaces(&[open("c9", "town-square", "Town Square")]);
        let t = "~~town-square~~ a~town-square ~unknown ~ x_~town-square";
        let m = posted(t, &HashMap::new(), &s);
        assert_eq!(m.text, t);
        assert!(m.mentions.is_empty());
        // `@` and `~` in one message do not interfere.
        let k = known(&[user("u2", "bob", false)]);
        let m = posted("@bob in ~town-square", &k, &s);
        assert_eq!(m.text, "<@user:u2> in <#space:c9>");
        assert_eq!(m.mentions.len(), 2);
    }

    #[test]
    fn channel_names_are_found_at_word_starts_only_and_capped() {
        assert_eq!(
            mentioned_channel_names("~A-b_ x~y ~~z ~q.r (~c1) ~a-b"),
            ["a-b", "q", "c1"]
        );
        assert!(mentioned_channel_names(&format!("~{}", "a".repeat(65))).is_empty());
        assert_eq!(
            mentioned_channel_names(&format!("~{}", "a".repeat(64))).len(),
            1
        );
        let many: String = (0..15).map(|i| format!("~c{i} ")).collect();
        let n = mentioned_channel_names(&many);
        assert_eq!(n.len(), MAX_CHANNEL_LOOKUPS);
        assert_eq!(n[9], "c9");
    }

    #[test]
    fn a_channel_with_an_unusable_name_stays_text() {
        let mut c = open("c9", "town", "T");
        c.name = "bad name".into();
        let s: HashMap<String, MmChannel> = [("town".to_owned(), c)].into();
        let m = posted("~town", &HashMap::new(), &s);
        assert_eq!(m.text, "~town");
        assert!(m.mentions.is_empty());
    }

    #[test]
    fn mentioned_usernames_include_trimmed_variants() {
        let n = mentioned_usernames("hi @Bob. and @a-b- @x@y");
        assert!(n.contains(&"bob.".to_owned()));
        assert!(n.contains(&"bob".to_owned()));
        assert!(n.contains(&"a-b".to_owned()));
    }
}
