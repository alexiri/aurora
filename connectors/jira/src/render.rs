//! Neutral content → Jira Data Center wiki markup (docs/27 §Rendering, SEC-178).
//!
//! The Markdown is parsed and written again as wiki markup, so the only markup in the result is
//! what this module writes. The text of every other part is escaped, with the same rules as the
//! Jira app's `md2jira` helper (the vectors in `tests/fixtures/md2jira` are shared), plus what a
//! Jira Data Center was seen to do (10.3.28, `renderedBody`):
//!
//! - `\\` is a line break, so a backslash the agent wrote gets a zero-width space after it and
//!   never joins one written here (`\\{color:red}` runs the macro);
//! - `{{monospace}}` still resolves `[~name]`, `!image!` and `~subscript~`, so those are escaped
//!   in code spans;
//! - a `{code}` or `{noformat}` block ends at the first of either, and a `{quote}` ends at the
//!   first `{quote}`, even inside code, so none of them can be written inside a block.
//!
//! The result is checked again by [`is_safe`]; one that fails is posted as escaped plain text.
//! Everything here is pure: the caller looks the names up and hands them in as [`Lookups`].

use std::collections::BTreeMap;
use std::ops::Range;

use aurora_channels::content::{MentionToken, parse_mention_token};
use aurora_channels::{Block, Content};
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

const ZWSP: char = '\u{200B}';
/// Characters of the private use area mark converted parts while a line is escaped. The
/// agent's own are removed first.
const BOLD: char = '\u{E001}';
const ITALIC: char = '\u{E002}';
const STRIKE: char = '\u{E003}';
const KEPT_OPEN: char = '\u{E010}';
const KEPT_CLOSE: char = '\u{E011}';
const TOKEN_OPEN: char = '\u{E020}';
const TOKEN_CLOSE: char = '\u{E021}';
/// Stands for an escaped marker while pairs are looked for.
const MASK: char = '\u{E0FF}';

/// The languages `{code:<language>}` knows (Jira's list); others are `{noformat}`.
const CODE_LANGS: [&str; 29] = [
    "actionscript",
    "ada",
    "applescript",
    "c",
    "c#",
    "c++",
    "cpp",
    "css",
    "erlang",
    "go",
    "groovy",
    "haskell",
    "html",
    "java",
    "javascript",
    "json",
    "lua",
    "objc",
    "perl",
    "php",
    "python",
    "r",
    "ruby",
    "scala",
    "sql",
    "swift",
    "visualbasic",
    "xml",
    "yaml",
];
/// The macros that end a code block or a quote wherever they stand.
const BLOCK_MACROS: [&str; 3] = ["code", "noformat", "quote"];

/// What a message needs to be rendered, resolved by the caller.
#[derive(Debug, Clone, Default)]
pub struct Lookups {
    /// `<@user:REF>` / `<@bot:REF>` → Jira user name.
    pub users: BTreeMap<String, String>,
    /// `<#space:REF>` → project key.
    pub spaces: BTreeMap<String, String>,
    /// Lowercase user name → the name to mention: the speaker and the users Jira knows.
    pub allowed: BTreeMap<String, String>,
    /// `<@user:REF>` → words shown instead of a mention (`@name`).
    pub words: BTreeMap<String, String>,
}

/// The Markdown dialect read here. Footnotes, task lists and math stay text, as `md2jira`
/// writes them.
fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH
}

/// Whether `name` can be written inside `[~…]`: nothing in it can end or change the mention.
pub fn is_user_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 255
        && !name.chars().any(|c| {
            c.is_control()
                || is_invisible(c)
                || matches!(c, '[' | ']' | '|' | '{' | '}' | '\\' | '!')
        })
        && name.trim() == name
}

/// Characters that take no room.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
    )
}

fn is_private(c: char) -> bool {
    ('\u{E000}'..='\u{E0FF}').contains(&c)
}

// ------------------------------------------------------------ tokens

fn for_each_token(neutral: &str, mut f: impl FnMut(Range<usize>, MentionToken<'_>)) {
    let mut from = 0;
    while let Some(p) = neutral[from..].find('<') {
        let start = from + p;
        let Some(len) = neutral[start..].find('>') else {
            return;
        };
        match parse_mention_token(&neutral[start + 1..start + len]) {
            Some(t) => {
                f(start..start + len + 1, t);
                from = start + len + 1;
            }
            None => from = start + 1,
        }
    }
}

/// The user and project references mentioned in `neutral`.
pub fn token_refs(neutral: &str) -> (Vec<String>, Vec<String>) {
    let (mut users, mut spaces) = (Vec::<String>::new(), Vec::<String>::new());
    for_each_token(neutral, |_, t| {
        let (list, r) = match t {
            MentionToken::User(r) | MentionToken::Bot(r) => (&mut users, r),
            MentionToken::Space(r) => (&mut spaces, r),
            MentionToken::Here => return,
        };
        if !list.iter().any(|x| x == r) {
            list.push(r.to_owned());
        }
    });
    (users, spaces)
}

/// One neutral token, as written in text and as written in code.
struct Named {
    /// `Ok`: the user to mention. `Err`: words to show.
    text: Result<String, String>,
}

impl Named {
    fn words(&self) -> String {
        match &self.text {
            Ok(user) => format!("@{user}"),
            Err(words) => words.clone(),
        }
    }
}

/// The neutral text without the agent's private-use and control characters, each neutral
/// token replaced by a marker naming an entry of the returned list.
fn mark_tokens(neutral: &str, lk: &Lookups) -> (String, Vec<Named>) {
    let clean: String = neutral
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !is_private(*c) && (!c.is_control() || matches!(c, '\n' | '\t')))
        .collect();
    let mut out = String::with_capacity(clean.len());
    let mut list = Vec::new();
    let mut at = 0;
    for_each_token(&clean, |range, t| {
        let text = match t {
            MentionToken::Here => Err("@here".to_owned()),
            MentionToken::User(r) | MentionToken::Bot(r) => lk
                .users
                .get(r)
                .filter(|n| is_user_name(n))
                .cloned()
                .ok_or_else(|| {
                    lk.words
                        .get(r)
                        .cloned()
                        .unwrap_or_else(|| "[unknown user]".to_owned())
                }),
            MentionToken::Space(r) => Err(lk
                .spaces
                .get(r)
                .cloned()
                .unwrap_or_else(|| "[unknown project]".to_owned())),
        };
        out.push_str(&clean[at..range.start]);
        out.push(TOKEN_OPEN);
        out.push_str(&list.len().to_string());
        out.push(TOKEN_CLOSE);
        list.push(Named { text });
        at = range.end;
    });
    out.push_str(&clean[at..]);
    (out, list)
}

/// Replaces every token marker in `s` by `with` of its entry.
fn fill_tokens(s: &str, tokens: &[Named], mut with: impl FnMut(&Named) -> String) -> String {
    if !s.contains(TOKEN_OPEN) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find(TOKEN_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + TOKEN_OPEN.len_utf8()..];
        let end = after.find(TOKEN_CLOSE);
        let entry = end.and_then(|e| after[..e].parse::<usize>().ok().and_then(|i| tokens.get(i)));
        if let Some(t) = entry {
            out.push_str(&with(t));
        }
        rest = end.map_or("", |e| &after[e + TOKEN_CLOSE.len_utf8()..]);
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------ the tree

struct Node<'a> {
    event: Event<'a>,
    range: Range<usize>,
    children: Vec<Node<'a>>,
}

fn tree(text: &str) -> Vec<Node<'_>> {
    let mut stack: Vec<Node<'_>> = Vec::new();
    let mut top: Vec<Node<'_>> = Vec::new();
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        match event {
            Event::Start(_) => stack.push(Node {
                event,
                range,
                children: Vec::new(),
            }),
            Event::End(_) => {
                if let Some(done) = stack.pop() {
                    stack
                        .last_mut()
                        .map_or(&mut top, |n| &mut n.children)
                        .push(done);
                }
            }
            _ => stack
                .last_mut()
                .map_or(&mut top, |n| &mut n.children)
                .push(Node {
                    event,
                    range,
                    children: Vec::new(),
                }),
        }
    }
    top
}

fn is_inline(node: &Node<'_>) -> bool {
    match &node.event {
        Event::Start(tag) => matches!(
            tag,
            Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. } | Tag::Image { .. }
        ),
        Event::Rule => false,
        _ => true,
    }
}

// ------------------------------------------------------------ writing

/// One block of the result and where it stood in the source.
struct Written {
    text: String,
    range: Range<usize>,
}

struct Writer<'s> {
    source: &'s str,
    lk: &'s Lookups,
    tokens: Vec<Named>,
}

/// Markup kept out of the text until the line is escaped.
#[derive(Default)]
struct Line {
    text: String,
    kept: Vec<String>,
}

impl Line {
    fn keep(&mut self, markup: String) {
        self.text.push(KEPT_OPEN);
        self.text.push_str(&self.kept.len().to_string());
        self.text.push(KEPT_CLOSE);
        self.kept.push(markup);
    }
}

/// What surrounds the inline text being written.
#[derive(Clone, Copy, Default)]
struct Around {
    table: bool,
    /// A link's label: no mention is written there.
    label: bool,
}

fn restore(text: &str, kept: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(KEPT_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + KEPT_OPEN.len_utf8()..];
        let end = after.find(KEPT_CLOSE);
        if let Some(markup) =
            end.and_then(|e| after[..e].parse::<usize>().ok().and_then(|i| kept.get(i)))
        {
            out.push_str(markup);
        }
        rest = end.map_or("", |e| &after[e + KEPT_CLOSE.len_utf8()..]);
    }
    out.push_str(rest);
    out
}

/// A URL as wiki markup takes it: nothing in it can end a link, open a macro or an image.
fn encode_url(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.chars() {
        if c.is_whitespace()
            || c.is_control()
            || matches!(
                c,
                '|' | '[' | ']' | '{' | '}' | '<' | '>' | '"' | '\\' | '^' | '`' | '!'
            )
        {
            let mut bytes = [0u8; 4];
            for b in c.encode_utf8(&mut bytes).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Keeps every bare `http(s)` URL of `line` as it is (percent-encoding what could act).
fn keep_urls(line: &mut Line) {
    let text = std::mem::take(&mut line.text);
    let lower = text.to_ascii_lowercase();
    let mut at = 0;
    let mut from = 0;
    while let Some(p) = lower[from..].find("http") {
        let start = from + p;
        let scheme = if lower[start..].starts_with("http://") {
            7
        } else if lower[start..].starts_with("https://") {
            8
        } else {
            from = start + 4;
            continue;
        };
        let rest = &text[start..];
        let end = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '<' | '>' | '[' | ']') || is_private(c)
            })
            .unwrap_or(rest.len());
        let url = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '\'', '"']);
        if url.len() <= scheme {
            from = start + scheme;
            continue;
        }
        line.text.push_str(&text[at..start]);
        let encoded = encode_url(url);
        line.keep(encoded);
        at = start + url.len();
        from = at;
    }
    line.text.push_str(&text[at..]);
}

/// Writes `[~name]` for every `@name` that is an allowed user. The name is read as a reader
/// sees it; when what follows could join it, it stays words, which Jira does not notify.
fn keep_mentions(line: &mut Line, allowed: &BTreeMap<String, String>) {
    let text = std::mem::take(&mut line.text);
    let mut at = 0;
    for (i, _) in text.match_indices('@') {
        if i < at
            || text[..i]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        let rest = &text[i + 1..];
        if !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
            .unwrap_or(rest.len());
        let name = rest[..len].trim_end_matches(['.', '-']);
        let after = &rest[name.len()..];
        // A bold or strike marker only closes formatting; an emphasis or any other kept
        // part could join the name.
        let joined = after.starts_with(|c: char| {
            matches!(c, '\\' | '&' | '<' | '@' | '/')
                || c.is_alphanumeric()
                || is_invisible(c)
                || (is_private(c) && c != BOLD && c != STRIKE)
        });
        let Some(user) = allowed
            .get(&name.to_lowercase())
            .filter(|u| !joined && is_user_name(u))
        else {
            continue;
        };
        line.text.push_str(&text[at..i]);
        line.keep(format!("[~{user}]"));
        at = i + 1 + name.len();
    }
    line.text.push_str(&text[at..]);
}

/// Escapes the wiki markup of one line of plain text (the markers are left alone).
fn escape_plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if matches!(c, '{' | '}' | '[' | ']' | '|') {
            out.push('\\');
        }
        out.push(c);
    }
    for (marker, loose) in [
        ('*', false),
        ('_', true),
        ('-', false),
        ('+', false),
        ('^', false),
        ('~', false),
    ] {
        out = escape_pairs(&out, marker, loose);
    }
    let out = escape_citations(&out);
    let chars: Vec<char> = out.chars().collect();
    let mut done = String::with_capacity(out.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        let next = chars.get(i + 1).copied();
        // An image opener, and an emoticon such as `(x)`.
        let image = c == '!' && next.is_some_and(|n| !n.is_whitespace());
        let emoticon = c == '('
            && next.is_some_and(|n| "/xyni!?*+-".contains(n))
            && chars.get(i + 2) == Some(&')');
        if image || emoticon {
            done.push('\\');
        }
        done.push(c);
    }
    done
}

/// Escapes `marker` where Jira could pair it into formatting.
fn escape_pairs(text: &str, marker: char, loose: bool) -> String {
    let escaped = format!("\\{marker}");
    let masked: Vec<char> = text.replace(&escaped, &MASK.to_string()).chars().collect();
    let (mut opens, mut closes) = (Vec::new(), Vec::new());
    for (i, _) in masked.iter().enumerate().filter(|(_, c)| **c == marker) {
        let prev = i.checked_sub(1).map(|p| masked[p]);
        let next = masked.get(i + 1).copied();
        let beside = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace() && c != marker);
        let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
        if beside(next) && (loose || !word(prev)) {
            opens.push(i);
        }
        if beside(prev) && (loose || !word(next)) {
            closes.push(i);
        }
    }
    let pair = opens
        .first()
        .is_some_and(|o| closes.last().is_some_and(|c| o < c));
    let mut out = String::with_capacity(text.len() + 4);
    for (i, &c) in masked.iter().enumerate() {
        if pair && (opens.contains(&i) || closes.contains(&i)) {
            out.push('\\');
        }
        out.push(c);
    }
    out.replace(MASK, &escaped)
}

/// `??citation??` becomes `\?\?citation\?\?`.
fn escape_citations(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("??") {
        let inner = &rest[open + 2..];
        let close = inner.char_indices().skip(1).map(|(i, _)| i).find(|&i| {
            inner[i..].starts_with("??")
                && !inner.starts_with(char::is_whitespace)
                && !inner[..i].ends_with(char::is_whitespace)
        });
        let Some(close) = close else {
            out.push_str(&rest[..open + 2]);
            rest = inner;
            continue;
        };
        out.push_str(&rest[..open]);
        out.push_str("\\?\\?");
        out.push_str(&inner[..close]);
        out.push_str("\\?\\?");
        rest = &inner[close + 2..];
    }
    out.push_str(rest);
    out
}

/// A line starting `h1.` or `bq.` would be a heading or a quote.
fn escape_line_start(line: String) -> String {
    let trimmed = line.trim_start();
    let lead = line.len() - trimmed.len();
    let head = ["h1.", "h2.", "h3.", "h4.", "h5.", "h6.", "bq."]
        .into_iter()
        .find(|h| trimmed.starts_with(h) && trimmed[h.len()..].starts_with(char::is_whitespace));
    match head {
        Some(h) => {
            let dot = lead + h.len() - 1;
            format!("{}\\{}", &line[..dot], &line[dot..])
        }
        None => line,
    }
}

/// A backslash the agent wrote gets a zero-width space after it, so it never forms `\\` (a
/// line break) and never escapes what the connector writes next.
fn defuse_backslashes(s: &str) -> String {
    if s.contains('\\') {
        s.replace('\\', "\\\u{200B}")
    } else {
        s.to_owned()
    }
}

/// Code a `{code}`, `{noformat}` or `{quote}` block cannot be ended by.
fn defuse_block_macros(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    for (i, _) in lower.match_indices('{') {
        if BLOCK_MACROS.iter().any(|m| lower[i + 1..].starts_with(m)) {
            out.push_str(&line[at..=i]);
            out.push(ZWSP);
            at = i + 1;
        }
    }
    out.push_str(&line[at..]);
    out
}

fn code_opener(info: &str) -> String {
    let word = info
        .split(|c: char| c.is_whitespace() || c == ',')
        .find(|w| !w.is_empty())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let word = match word.as_str() {
        "js" => "javascript",
        "py" => "python",
        "yml" => "yaml",
        "golang" => "go",
        "rb" => "ruby",
        "csharp" | "cs" => "c#",
        "c++" => "cpp",
        other => other,
    };
    if is_code_lang(word) {
        format!("{{code:{word}}}")
    } else {
        "{noformat}".to_owned()
    }
}

fn is_code_lang(word: &str) -> bool {
    CODE_LANGS.contains(&word)
}

impl Writer<'_> {
    /// The inline text of `nodes` added to `line`.
    fn inline(&self, nodes: &[Node<'_>], line: &mut Line, around: Around) {
        for node in nodes {
            match &node.event {
                Event::Text(t) => line.text.push_str(t),
                Event::Html(t) | Event::InlineHtml(t) | Event::InlineMath(t) => {
                    line.text.push_str(t)
                }
                Event::DisplayMath(t) => line.text.push_str(t),
                Event::SoftBreak | Event::HardBreak => line.text.push('\n'),
                Event::Code(code) => {
                    let markup = self.code_span(code, around);
                    line.keep(markup);
                }
                Event::Start(Tag::Strong) => self.marked(node, line, around, BOLD),
                Event::Start(Tag::Emphasis) => self.marked(node, line, around, ITALIC),
                Event::Start(Tag::Strikethrough) => self.marked(node, line, around, STRIKE),
                Event::Start(Tag::Link {
                    dest_url,
                    link_type,
                    ..
                }) => self.link(node, dest_url, *link_type, line, around),
                Event::Start(Tag::Image { dest_url, .. }) => {
                    line.keep("\\!".to_owned());
                    self.inline(&node.children, line, around);
                    line.text.push_str(&format!(" ({dest_url})"));
                }
                _ => self.inline(&node.children, line, around),
            }
        }
    }

    fn marked(&self, node: &Node<'_>, line: &mut Line, around: Around, marker: char) {
        line.text.push(marker);
        self.inline(&node.children, line, around);
        line.text.push(marker);
    }

    fn code_span(&self, code: &str, around: Around) -> String {
        let words = fill_tokens(code, &self.tokens, Named::words);
        let chars: Vec<char> = defuse_backslashes(&words)
            .replace('\n', " ")
            .chars()
            .collect();
        let mut body = String::from("{{");
        for (i, &c) in chars.iter().enumerate() {
            // The last character is followed by the closing braces.
            let image = c == '!' && chars.get(i + 1).is_none_or(|n| !n.is_whitespace());
            if matches!(c, '{' | '}' | '[' | ']' | '~') || image || (c == '|' && around.table) {
                body.push('\\');
            }
            body.push(c);
        }
        body.push_str("}}");
        body
    }

    fn link(&self, node: &Node<'_>, dest: &str, kind: LinkType, line: &mut Line, around: Around) {
        let dest = fill_tokens(dest, &self.tokens, Named::words);
        let dest = if kind == LinkType::Email {
            format!("mailto:{dest}")
        } else {
            dest
        };
        if !aurora_core::sanitize::allowed_link_scheme(&dest) {
            self.inline(&node.children, line, around);
            line.text.push_str(&format!(" ({dest})"));
            return;
        }
        if matches!(kind, LinkType::Autolink | LinkType::Email) {
            line.keep(encode_url(&dest));
            return;
        }
        let shown = fill_tokens(&visible(&node.children), &self.tokens, Named::words);
        let inner = Around {
            label: true,
            ..around
        };
        let mut label = Line::default();
        self.inline(&node.children, &mut label, inner);
        // Jira may split a link at an escaped `\|` too, so a label never holds a `|`: what
        // followed it would be the link's target, a mention among them.
        let label = self
            .finish(label, inner)
            .replace('\n', " ")
            .replace("\\|", "¦")
            .replace('|', "¦");
        let url = encode_url(&dest);
        line.keep(if label.trim().is_empty() {
            format!("[{url}]")
        } else {
            format!("[{label}|{url}]")
        });
        // A label naming another host than the link goes to says where it goes.
        if let Some(host) = aurora_core::sanitize::link_host_lie(&shown, &dest)
            && !self.source[node.range.end..].starts_with(&format!(" (→ {host})"))
        {
            line.text.push_str(&format!(" (→ {host})"));
        }
    }

    /// A line (or several) of inline text, escaped and with its markup put back.
    fn finish(&self, mut line: Line, around: Around) -> String {
        line.text = defuse_backslashes(&line.text);
        keep_urls(&mut line);
        if !around.label {
            keep_mentions(&mut line, &self.lk.allowed);
        }
        let text = std::mem::take(&mut line.text);
        // The neutral tokens of this text.
        let mut parts = Line {
            text: String::new(),
            kept: std::mem::take(&mut line.kept),
        };
        let mut rest = text.as_str();
        while let Some(start) = rest.find(TOKEN_OPEN) {
            let (before, from) = rest.split_at(start);
            parts.text.push_str(before);
            let end = from
                .find(TOKEN_CLOSE)
                .map_or(from.len(), |e| e + TOKEN_CLOSE.len_utf8());
            let markup = fill_tokens(&from[..end], &self.tokens, |t| match &t.text {
                Ok(user) if !around.label => format!("[~{user}]"),
                _ => escape_plain(&t.words()),
            });
            parts.keep(markup);
            rest = &from[end..];
        }
        parts.text.push_str(rest);
        let escaped: Vec<String> = parts
            .text
            .split('\n')
            .map(|l| {
                let l = escape_line_start(escape_plain(l))
                    .replace(BOLD, "*")
                    .replace(ITALIC, "_")
                    .replace(STRIKE, "-");
                // A token's markup may sit inside a link's label, which is itself kept.
                restore(&restore(&l, &parts.kept), &parts.kept)
            })
            .collect();
        escaped.join("\n")
    }

    fn paragraph(&self, nodes: &[Node<'_>], around: Around) -> String {
        let mut line = Line::default();
        self.inline(nodes, &mut line, around);
        self.finish(line, around)
    }

    /// The blocks of `nodes`; `marks` are the list markers around them.
    fn blocks(&self, nodes: &[Node<'_>], marks: &str, quoted: bool) -> Vec<Written> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < nodes.len() {
            let node = &nodes[i];
            if is_inline(node) && !matches!(node.event, Event::Html(_)) {
                let len = nodes[i..]
                    .iter()
                    .take_while(|n| is_inline(n) && !matches!(n.event, Event::Html(_)))
                    .count();
                out.push(Written {
                    text: self.paragraph(&nodes[i..i + len], Around::default()),
                    range: node.range.start..nodes[i + len - 1].range.end,
                });
                i += len;
                continue;
            }
            i += 1;
            let range = node.range.clone();
            match &node.event {
                Event::Rule => out.push(Written {
                    text: "----".to_owned(),
                    range,
                }),
                Event::Html(h) => out.push(Written {
                    text: self.raw(h),
                    range,
                }),
                Event::Start(Tag::Heading { level, .. }) => {
                    let text = self
                        .paragraph(&node.children, Around::default())
                        .replace('\n', " ");
                    out.push(Written {
                        text: format!("h{}. {text}", *level as u8),
                        range,
                    });
                }
                Event::Start(Tag::CodeBlock(kind)) => out.push(Written {
                    text: self.code_block(kind, &node.children),
                    range,
                }),
                Event::Start(Tag::List(first)) => {
                    let mark = if first.is_some() { '#' } else { '*' };
                    let marks = format!("{marks}{mark}");
                    for item in &node.children {
                        out.push(Written {
                            text: self.item(item, &marks, quoted),
                            range: item.range.clone(),
                        });
                    }
                }
                Event::Start(Tag::BlockQuote(_)) => {
                    let inner = self.blocks(&node.children, "", true);
                    // Quotes do not nest in Jira: an inner one is part of the outer.
                    if quoted {
                        out.extend(inner);
                        continue;
                    }
                    let text = self.join(inner);
                    let one_line = !text.contains('\n') && !text.starts_with('{');
                    out.push(Written {
                        text: if one_line {
                            format!("bq. {text}")
                        } else {
                            format!("{{quote}}\n{text}\n{{quote}}")
                        },
                        range,
                    });
                }
                Event::Start(Tag::Table(_)) => out.push(Written {
                    text: self.table(&node.children),
                    range,
                }),
                Event::Start(Tag::HtmlBlock) => {
                    let html: String = node
                        .children
                        .iter()
                        .filter_map(|c| match &c.event {
                            Event::Html(t) | Event::Text(t) => Some(t.as_ref()),
                            _ => None,
                        })
                        .collect();
                    out.push(Written {
                        text: self.raw(&html),
                        range,
                    });
                }
                _ => out.extend(self.blocks(&node.children, marks, quoted)),
            }
        }
        out
    }

    /// Raw HTML is shown as written.
    fn raw(&self, html: &str) -> String {
        let line = Line {
            text: html.trim_end_matches('\n').to_owned(),
            kept: Vec::new(),
        };
        self.finish(line, Around::default())
    }

    fn item(&self, item: &Node<'_>, marks: &str, quoted: bool) -> String {
        let inner = self.blocks(&item.children, marks, quoted);
        let nested_first = item
            .children
            .first()
            .is_some_and(|c| matches!(c.event, Event::Start(Tag::List(_))));
        let text = self.join(inner);
        if text.is_empty() {
            format!("{marks} ")
        } else if nested_first {
            format!("{marks} \n{text}")
        } else if text.starts_with('{') && !text.starts_with("{{") {
            // A block opener stands on its own line.
            format!("{marks} \n{text}")
        } else {
            format!("{marks} {text}")
        }
    }

    fn code_block(&self, kind: &CodeBlockKind<'_>, children: &[Node<'_>]) -> String {
        let opener = match kind {
            CodeBlockKind::Fenced(info) => code_opener(info),
            CodeBlockKind::Indented => "{noformat}".to_owned(),
        };
        let closer = if opener.starts_with("{code") {
            "{code}"
        } else {
            "{noformat}"
        };
        let code: String = children
            .iter()
            .filter_map(|c| match &c.event {
                Event::Text(t) => Some(t.as_ref()),
                _ => None,
            })
            .collect();
        let code = fill_tokens(&code, &self.tokens, Named::words);
        let mut out = opener;
        for line in code.strip_suffix('\n').unwrap_or(&code).split('\n') {
            out.push('\n');
            out.push_str(&defuse_block_macros(line));
        }
        out.push('\n');
        out.push_str(closer);
        out
    }

    fn table(&self, rows: &[Node<'_>]) -> String {
        let around = Around {
            table: true,
            label: false,
        };
        let cells = |row: &Node<'_>| -> Vec<String> {
            row.children
                .iter()
                .map(|cell| {
                    let text = self.paragraph(&cell.children, around).replace('\n', " ");
                    if text.is_empty() {
                        " ".to_owned()
                    } else {
                        text
                    }
                })
                .collect()
        };
        rows.iter()
            .map(|row| match row.event {
                Event::Start(Tag::TableHead) => format!("||{}||", cells(row).join("||")),
                _ => format!("|{}|", cells(row).join("|")),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The blocks joined, with a blank line where the source had one.
    fn join(&self, blocks: Vec<Written>) -> String {
        let mut out = String::new();
        let mut previous: Option<Range<usize>> = None;
        for block in blocks {
            if previous.is_some() {
                out.push('\n');
                if blank_before(self.source, block.range.start) {
                    out.push('\n');
                }
            }
            out.push_str(&block.text);
            previous = Some(block.range);
        }
        out
    }
}

/// Whether a blank line (quote markers aside) precedes the block at `start`.
fn blank_before(source: &str, start: usize) -> bool {
    let before = source[..start].trim_end_matches([' ', '\t', '>']);
    let Some(before) = before.strip_suffix('\n') else {
        return false;
    };
    before.trim_end_matches([' ', '\t', '>']).ends_with('\n')
}

/// The text of `nodes` as a reader sees it.
fn visible(nodes: &[Node<'_>]) -> String {
    nodes
        .iter()
        .map(|n| match &n.event {
            Event::Text(t) | Event::Code(t) => t.to_string(),
            Event::SoftBreak | Event::HardBreak => " ".to_owned(),
            _ => visible(&n.children),
        })
        .collect()
}

// ------------------------------------------------------------ Jira-style links

/// Whether an odd number of backslashes precedes `at`.
fn escaped(bytes: &[u8], at: usize) -> bool {
    bytes[..at]
        .iter()
        .rev()
        .take_while(|b| **b == b'\\')
        .count()
        % 2
        == 1
}

/// The bytes of `source` that are code, tables, links, images or raw HTML; and those that are
/// links or images alone.
fn not_ordinary_text(source: &str) -> (Vec<bool>, Vec<bool>) {
    let mut mask = vec![false; source.len()];
    let mut links = mask.clone();
    for (event, range) in Parser::new_ext(source, options()).into_offset_iter() {
        if matches!(event, Event::Start(Tag::Link { .. } | Tag::Image { .. })) {
            links[range.clone()].fill(true);
        }
        if matches!(
            event,
            Event::Code(_)
                | Event::Html(_)
                | Event::InlineHtml(_)
                | Event::Start(
                    Tag::CodeBlock(_)
                        | Tag::HtmlBlock
                        | Tag::Table(_)
                        | Tag::Link { .. }
                        | Tag::Image { .. }
                )
        ) {
            mask[range].fill(true);
        }
    }
    (mask, links)
}

/// The label and address of a `[label|address]` starting at `open`, and where it ends.
fn jira_link(source: &str, open: usize) -> Option<(&str, &str, usize)> {
    let bytes = source.as_bytes();
    let rest = &source[open + 1..];
    let bar = rest.find(['[', ']', '|', '\n'])?;
    let label = &rest[..bar];
    let after = &rest[bar + 1..];
    let end = after.find(|c: char| matches!(c, '[' | ']' | '|') || c.is_whitespace())?;
    let address = &after[..end];
    let (bar_at, end_at) = (open + 1 + bar, open + 2 + bar + end);
    let scheme = address.split_once(':').map(|(s, _)| s);
    let ok = bytes[bar_at] == b'|'
        && bytes[end_at] == b']'
        && !escaped(bytes, bar_at)
        && !escaped(bytes, end_at)
        && !label.trim().is_empty()
        && !label.trim_start().trim_start_matches('\\').starts_with('~')
        && scheme.is_some_and(|s| {
            ["http", "https", "mailto"]
                .iter()
                .any(|a| a.eq_ignore_ascii_case(s))
        });
    ok.then_some((label, address, end_at + 1))
}

/// Writes each Jira-style `[label|address]` in ordinary text as the Markdown link
/// `[label](address)`, so that it is checked and written as any other link. Not an image: one
/// after `!` stays text.
fn jira_links(source: String) -> String {
    if !source.contains('|') {
        return source;
    }
    let (mask, links) = not_ordinary_text(&source);
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut at = 0;
    for (open, _) in source.match_indices('[') {
        if open < at
            || mask[open]
            || escaped(bytes, open)
            || (open > 0 && bytes[open - 1] == b'!' && !escaped(bytes, open - 1))
        {
            continue;
        }
        let Some((label, address, end)) = jira_link(&source, open) else {
            continue;
        };
        // A link inside, such as an autolink in the label, would make a link of a link.
        if mask[open + 1 + label.len()] || mask[end - 1] || links[open..end].contains(&true) {
            continue;
        }
        // The `<…>` destination takes parentheses; its own delimiters are encoded.
        let address = address.replace('<', "%3C").replace('>', "%3E");
        out.push_str(&source[at..open]);
        out.push_str(&format!("[{label}](<{address}>)"));
        at = end;
    }
    out.push_str(&source[at..]);
    out
}

/// Neutral Markdown → wiki markup, before the re-check.
pub fn convert(neutral: &str, lk: &Lookups) -> String {
    let (source, tokens) = mark_tokens(neutral, lk);
    let source = jira_links(source);
    let writer = Writer {
        source: &source,
        lk,
        tokens,
    };
    let blocks = writer.blocks(&tree(&source), "", false);
    writer.join(blocks).trim_end_matches('\n').to_owned()
}

/// Neutral text → what is posted on Jira.
pub fn render_text(neutral: &str, lk: &Lookups) -> String {
    let out = convert(neutral, lk);
    let mut allowed = lk.allowed.clone();
    allowed.extend(lk.users.values().map(|u| (u.to_lowercase(), u.clone())));
    if is_safe(&out, &allowed) {
        return out;
    }
    tracing::warn!("converted Jira text failed the safety re-check; posting it as plain text");
    plain(neutral)
}

/// The fallback: every character that could be markup escaped, so Jira shows the text as
/// written. Nothing in it is live.
pub fn plain(neutral: &str) -> String {
    let (marked, tokens) = mark_tokens(neutral, &Lookups::default());
    let text = fill_tokens(&marked, &tokens, Named::words);
    let mut out = String::with_capacity(text.len() + 16);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\u{200B}"),
            '{' | '}' | '[' | ']' | '|' | '*' | '_' | '-' | '+' | '^' | '~' | '?' | '!' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

// ------------------------------------------------------------ the re-check

/// The last check, on the finished wiki markup and independent of how it was written: outside
/// `{code}` and `{noformat}` blocks, every `{`, `[` and image `!` is escaped unless it is
/// monospace, the `{quote}` line, a link under the link rules or a mention of an `allowed`
/// user; no `\\`; and nothing inside a block can end it or the quote around it.
pub fn is_safe(wiki: &str, allowed: &BTreeMap<String, String>) -> bool {
    let mut closer: Option<&str> = None;
    for line in wiki.split('\n') {
        match closer {
            Some(end) if line == end => closer = None,
            Some(_) => {
                let lower = line.to_ascii_lowercase();
                if lower
                    .match_indices('{')
                    .any(|(i, _)| BLOCK_MACROS.iter().any(|m| lower[i + 1..].starts_with(m)))
                {
                    return false;
                }
            }
            None if line == "{noformat}" => closer = Some("{noformat}"),
            None if line
                .strip_prefix("{code:")
                .and_then(|l| l.strip_suffix('}'))
                .is_some_and(is_code_lang) =>
            {
                closer = Some("{code}")
            }
            None if line == "{quote}" => {}
            None => {
                if !safe_line(&line.chars().collect::<Vec<_>>(), allowed) {
                    return false;
                }
            }
        }
    }
    closer.is_none()
}

fn safe_line(chars: &[char], allowed: &BTreeMap<String, String>) -> bool {
    let mut mono = false;
    let mut i = 0;
    while i < chars.len() {
        let next = chars.get(i + 1).copied();
        match chars[i] {
            '\\' if next == Some('\\') => return false,
            '\\' => {
                i += 2;
                continue;
            }
            '{' if next == Some('{') && !mono => {
                mono = true;
                i += 2;
                continue;
            }
            '}' if next == Some('}') && mono => {
                mono = false;
                i += 2;
                continue;
            }
            '{' | '}' | ']' => return false,
            '[' if mono => return false,
            '[' => {
                let Some((parts, end)) = link_parts(chars, i + 1) else {
                    return false;
                };
                if !safe_link(&parts, allowed) {
                    return false;
                }
                i = end;
                continue;
            }
            '!' if next.is_some_and(|n| !n.is_whitespace()) => return false,
            _ => {}
        }
        i += 1;
    }
    !mono
}

/// The parts of a link, split at unescaped `|`, and where it ends.
fn link_parts(chars: &[char], from: usize) -> Option<(Vec<String>, usize)> {
    let mut parts = vec![String::new()];
    let mut i = from;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                if chars.get(i + 1) == Some(&'\\') {
                    return None;
                }
                let part = parts.last_mut()?;
                part.push('\\');
                part.extend(chars.get(i + 1));
                i += 2;
                continue;
            }
            ']' => return Some((parts, i + 1)),
            '[' => return None,
            '|' => parts.push(String::new()),
            c => parts.last_mut()?.push(c),
        }
        i += 1;
    }
    None
}

fn safe_link(parts: &[String], allowed: &BTreeMap<String, String>) -> bool {
    if let [only] = parts
        && let Some(name) = only.strip_prefix('~')
    {
        return allowed.values().any(|a| a == name);
    }
    let (label, url) = match parts {
        [url] => (None, url),
        [label, url] => (Some(label), url),
        _ => return false,
    };
    let url_ok = aurora_core::sanitize::allowed_link_scheme(url)
        && !url.starts_with(['~', '^', '#', '/'])
        && url.contains(':')
        && !url
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '{' | '}' | '\\' | '!'));
    // A label holds text and monospace only, and no `|`, escaped or not.
    url_ok
        && label.is_none_or(|l| {
            !l.contains('|') && safe_line(&l.chars().collect::<Vec<_>>(), &BTreeMap::new())
        })
}

// ------------------------------------------------------------ content

/// A message's text and card as one neutral Markdown text. A tracker has no buttons or menus:
/// the card's action tokens are never written (the core's card carries a dashboard link). A
/// progress card is never posted.
pub fn compose(content: &Content) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(t) = content.text.as_deref().filter(|t| !t.is_empty()) {
        parts.push(t.to_owned());
    }
    for block in content.card.iter().flat_map(|c| &c.blocks) {
        match block {
            Block::Header { text } => parts.push(format!("**{text}**")),
            Block::Text { text } | Block::Context { text } => parts.push(text.clone()),
            Block::Fields { pairs } => parts.push(
                pairs
                    .iter()
                    .map(|f| format!("- **{}:** {}", f.label, f.value))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            Block::Link { label, url } => {
                let label = label.replace('[', "\\[").replace(']', "\\]");
                parts.push(format!("[{label}]({url})"));
            }
            Block::Buttons { .. } | Block::Select { .. } | Block::Input { .. } => {}
        }
    }
    parts.join("\n\n")
}

/// The names written as `@name` in the text of `neutral` (not in code): the ones worth asking
/// Jira about.
pub fn mention_names(neutral: &str) -> Vec<String> {
    let (source, tokens) = mark_tokens(neutral, &Lookups::default());
    let mut view = String::new();
    let mut code = false;
    for event in Parser::new_ext(&source, options()) {
        match event {
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::End(TagEnd::CodeBlock) => code = false,
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) if !code => view.push_str(&t),
            _ => view.push(' '),
        }
    }
    let view = fill_tokens(&view, &tokens, |_| " ".to_owned());
    // The writer's own rule reads the names, so both agree on where a name ends.
    let mut out: Vec<String> = Vec::new();
    for (i, _) in view.match_indices('@') {
        if view[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        let rest = &view[i + 1..];
        if !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
            .unwrap_or(rest.len());
        let name = rest[..len].trim_end_matches(['.', '-']).to_lowercase();
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}
