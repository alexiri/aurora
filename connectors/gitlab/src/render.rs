//! Neutral content → GitLab Flavored Markdown (docs/26 §Rendering). GitLab renders the neutral
//! Markdown natively, so the connector edits only what would act or ping:
//!
//! 1. neutral mention tokens become GitLab names;
//! 2. every `@name` that is not an allowed user is wrapped in a code span (`@all`, `@here` and
//!    group mentions never notify), the entity spellings of `@` included;
//! 3. every line GitLab could run as a quick action gets a zero-width space before its `/`;
//! 4. the result is checked again and posted as escaped plain text if it could show an image or
//!    a dishonest link.
//!
//! Everything here is pure: the caller looks the names up and hands them in as [`Lookups`].

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use aurora_channels::content::{MentionToken, parse_mention_token};
use aurora_channels::{Block, Content};
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};

const ZWSP: char = '\u{200B}';
/// Names that address everybody, whatever a user lookup says.
const BROADCAST: [&str; 4] = ["all", "here", "channel", "everyone"];

/// What a message needs to be rendered, resolved by the caller.
#[derive(Debug, Clone, Default)]
pub struct Lookups {
    /// `<@user:ID>` / `<@bot:ID>` → username.
    pub users: BTreeMap<String, String>,
    /// `<#space:ID>` → project path.
    pub spaces: BTreeMap<String, String>,
    /// Lowercase usernames that may be mentioned: the speaker and the users GitLab knows.
    pub allowed: BTreeSet<String>,
}

/// The Markdown dialect of `13 §4.3`, which GitLab reads.
fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_MATH
        | Options::ENABLE_GFM
}

/// Byte ranges of the code (spans, fenced and indented blocks) in `text`.
fn code_ranges(text: &str) -> Vec<Range<usize>> {
    Parser::new_ext(text, options())
        .into_offset_iter()
        .filter(|(e, _)| matches!(e, Event::Code(_) | Event::Start(Tag::CodeBlock(_))))
        .map(|(_, r)| r)
        .collect()
}

fn inside(ranges: &[Range<usize>], i: usize) -> bool {
    ranges.iter().any(|r| r.contains(&i))
}

// ------------------------------------------------------------ quick actions

/// Characters that take no room, so a command written behind them looks like a command.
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

/// The one kind of code whose lines are left alone: a backtick fence at the start of a line,
/// closed, with no other fence line inside. Every other block GitLab might read differently from
/// this parser, so its lines are escaped like text.
fn plain_fences(text: &str) -> Vec<Range<usize>> {
    Parser::new_ext(text, options())
        .into_offset_iter()
        .filter(|(e, r)| {
            matches!(e, Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))))
                && (r.start == 0 || text[..r.start].ends_with('\n'))
                && is_plain_fence(&text[r.clone()])
        })
        .map(|(_, r)| r)
        .collect()
}

fn is_plain_fence(block: &str) -> bool {
    let lines: Vec<&str> = block.trim_end_matches(['\n', '\r']).split('\n').collect();
    let [first, inner @ .., last] = lines.as_slice() else {
        return false;
    };
    let open = first.len() - first.trim_start_matches('`').len();
    let close = last.trim_end();
    open >= 3
        && close.len() >= open
        && close.bytes().all(|b| b == b'`')
        && !inner.iter().any(|l| {
            l.split('\r')
                .any(|part| part.trim_start().starts_with("```"))
        })
}

/// Where in `line` a command (or an include directive) would start, behind blanks, invisible
/// characters and Markdown's block markers.
fn command_at(line: &str) -> Option<usize> {
    let mut rest = line;
    loop {
        let before = rest.len();
        rest = rest.trim_start_matches(|c: char| {
            c.is_whitespace() || is_invisible(c) || matches!(c, '>' | '|' | '#')
        });
        for task in ["[ ]", "[x]", "[X]"] {
            rest = rest.strip_prefix(task).unwrap_or(rest);
        }
        if let Some(r) = rest.strip_prefix(['-', '*', '+'])
            && r.starts_with(char::is_whitespace)
        {
            rest = r;
        }
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if (1..=9).contains(&digits)
            && let Some(r) = rest[digits..].strip_prefix(['.', ')'])
            && r.starts_with(char::is_whitespace)
        {
            rest = r;
        }
        if rest.len() == before {
            break;
        }
    }
    let at = line.len() - rest.len();
    if rest.starts_with("::include") {
        return Some(at);
    }
    // The slash, also as Markdown renders it from an escape or an entity.
    let after = rest
        .strip_prefix('/')
        .or_else(|| rest.strip_prefix("\\/"))
        .or_else(|| reference_to(rest, '/', "sol", false).map(|len| &rest[len..]))?;
    after
        .trim_start_matches(is_invisible)
        .starts_with(|c: char| c.is_ascii_alphabetic())
        .then_some(at)
}

/// Puts a zero-width space before the `/` of every line GitLab could run as a quick action
/// (`/merge`, `/close`, and whatever it adds later), outside a plain code fence. GitLab shows
/// such a line and runs nothing (measured on CE 19.5.9). The same stops an include directive.
pub fn quick_actions(text: &str) -> String {
    let protected = plain_fences(text);
    let mut out = String::with_capacity(text.len() + 8);
    let mut at = 0;
    for line in text.split_inclusive(['\n', '\r']) {
        match command_at(line).filter(|_| !inside(&protected, at)) {
            Some(i) => {
                out.push_str(&line[..i]);
                out.push(ZWSP);
                out.push_str(&line[i..]);
            }
            None => out.push_str(line),
        }
        at += line.len();
    }
    out
}

// ------------------------------------------------------------ mentions

/// One `@name` as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    /// Without the `@`; a group path keeps its `/`.
    pub name: String,
    /// What follows may be read as part of the name (a backslash escape, an entity or a
    /// comment, in the name or at its start): GitLab may render a longer name than the one
    /// written here, so nobody can say whom it would notify.
    pub open: bool,
}

/// Whether GitLab may join what follows to a name: `ann\-team` and `ann&#45;team` render as
/// `ann-team`.
fn continues(rest: &str) -> bool {
    rest.starts_with(['\\', '&']) || rest.starts_with("<!")
}

/// Every `@name` that is not in one of the `skip` ranges and not directly after a letter or a
/// digit (an e-mail address). A `_` before the `@` is no such letter: it may be emphasis, which
/// GitLab renders away.
fn spans_outside(text: &str, skip: &[Range<usize>]) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for (i, _) in text.match_indices('@') {
        if inside(skip, i)
            || text[..i]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            continue;
        }
        let rest = &text[i + 1..];
        let named = rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
        let len = if named {
            rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '/')))
                .unwrap_or(rest.len())
        } else {
            0
        };
        // An invisible character after a name may be dropped, joining what follows to it.
        let open = continues(&rest[len..]) || (named && rest[len..].starts_with(is_invisible));
        if !named && !open {
            continue;
        }
        let name = rest[..len].trim_end_matches(['.', '-', '/']);
        out.push(Span {
            start: i,
            end: i + 1 + name.len(),
            name: name.to_owned(),
            open,
        });
    }
    out
}

/// Every `@name` of `text` outside code that GitLab can read as a mention.
pub fn mention_spans(text: &str) -> Vec<Span> {
    spans_outside(text, &code_ranges(text))
}

/// The lowercase names of `text` worth asking GitLab about (a group path, a broadcast word and
/// a name that may be longer than written are never allowed).
pub fn mention_names(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in mention_spans(&decode_at_entities(text)) {
        let n = s.name.to_ascii_lowercase();
        if !s.open && !n.contains('/') && !BROADCAST.contains(&n.as_str()) && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// `body` as a reader sees it, without its code: escapes and entities decoded and the pieces
/// they split joined again; other markup separates.
pub fn rendered_text(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut code = false;
    for e in Parser::new_ext(body, options()) {
        match e {
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::End(TagEnd::CodeBlock) => code = false,
            Event::Text(t) if !code => out.push_str(&t),
            Event::Html(t) | Event::InlineMath(t) | Event::DisplayMath(t) => out.push_str(&t),
            _ => out.push(' '),
        }
    }
    out
}

/// Every `@name` of an already rendered text, where nothing is code or markup any more.
pub fn rendered_mentions(view: &str) -> Vec<Span> {
    spans_outside(view, &[])
}

/// Whether the span may stay a live mention.
fn is_allowed(span: &Span, allowed: &BTreeSet<String>) -> bool {
    let name = span.name.to_ascii_lowercase();
    !span.open
        && !name.contains('/')
        && !BROADCAST.contains(&name.as_str())
        && allowed.contains(&name)
}

/// Puts `mark` after the `@` of every name that may not stay live, wherever it stands: for the
/// plain-text fallback, whose escaping turns code back into text.
fn break_every_mention(text: &str, allowed: &BTreeSet<String>, mark: char) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut at = 0;
    for span in spans_outside(text, &[]) {
        if is_allowed(&span, allowed) {
            continue;
        }
        out.push_str(&text[at..=span.start]);
        out.push(mark);
        at = span.start + 1;
    }
    out.push_str(&text[at..]);
    out
}

/// Byte ranges of link destinations, where a code span cannot be written.
fn destination_ranges(text: &str) -> Vec<Range<usize>> {
    let parser = Parser::new_ext(text, options());
    let mut out: Vec<Range<usize>> = parser
        .reference_definitions()
        .iter()
        .map(|(_, d)| d.span.clone())
        .collect();
    for (e, r) in parser.into_offset_iter() {
        if let Event::Start(Tag::Link { link_type, .. } | Tag::Image { link_type, .. }) = e {
            match link_type {
                LinkType::Autolink => out.push(r),
                LinkType::Inline => {
                    if let Some(p) = text[r.clone()].rfind("](") {
                        out.push(r.start + p + 2..r.end);
                    }
                }
                _ => {}
            }
        }
    }
    out
}

/// The destinations of the links and images of `body`, as GitLab wrote them.
pub fn link_destinations(body: &str) -> Vec<String> {
    Parser::new_ext(body, options())
        .filter_map(|e| match e {
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                Some(dest_url.to_string())
            }
            _ => None,
        })
        .collect()
}

/// The length of the reference to `wanted` that starts `text`: `&#N;`, `&#xN;` or `&name;`.
/// With `bare`, a numeric one needs no `;` (an HTML parser reads it all the same).
fn reference_to(text: &str, wanted: char, name: &str, bare: bool) -> Option<usize> {
    let rest = text.strip_prefix('&')?;
    let Some(number) = rest.strip_prefix('#') else {
        let after = rest.strip_prefix(name)?;
        return after.starts_with(';').then(|| name.len() + 2);
    };
    let (digits, radix, head) = match number.strip_prefix(['x', 'X']) {
        Some(hex) => (hex, 16, 3),
        None => (number, 10, 2),
    };
    let len = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    if u32::from_str_radix(&digits[..len], radix) != Ok(u32::from(wanted)) {
        return None;
    }
    let closed = digits[len..].starts_with(';');
    (closed || bare).then(|| head + len + usize::from(closed))
}

/// Writes the entity spellings of `@` (`&#64;`, `&#x40;`, `&commat;`) as `@` outside code:
/// GitLab reads them as mentions, so they must meet the same rule.
fn decode_at_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let code = code_ranges(text);
    let literal = literal_ranges(text);
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (i, _) in text.match_indices('&') {
        if i < done || inside(&code, i) {
            continue;
        }
        if let Some(len) = reference_to(&text[i..], '@', "commat", inside(&literal, i)) {
            out.push_str(&text[done..i]);
            out.push('@');
            done = i + len;
        }
    }
    out.push_str(&text[done..]);
    out
}

/// Raw HTML (blocks and inline tags) and math: what GitLab's HTML parser reads as it is written.
fn literal_ranges(text: &str) -> Vec<Range<usize>> {
    Parser::new_ext(text, options())
        .into_offset_iter()
        .filter(|(e, _)| {
            matches!(
                e,
                Event::InlineMath(_)
                    | Event::DisplayMath(_)
                    | Event::Html(_)
                    | Event::InlineHtml(_)
            )
        })
        .map(|(_, r)| r)
        .collect()
}

/// Breaks **every** `@` in raw HTML and math, whatever stands around it: GitLab decodes an
/// entity with no `;` there (`&#32@all`, `&nbsp@all`), so a letter or digit before the `@` does
/// not make it an address, and no name there is surely read as written.
fn break_literal(text: &str) -> String {
    if !text.contains('@') {
        return text.to_owned();
    }
    let literal = literal_ranges(text);
    let mut out = String::with_capacity(text.len() + 8);
    let mut at = 0;
    for (i, _) in text.match_indices('@') {
        if inside(&literal, i) && !text[i + 1..].starts_with(ZWSP) {
            out.push_str(&text[at..=i]);
            out.push(ZWSP);
            at = i + 1;
        }
    }
    out.push_str(&text[at..]);
    out
}

/// Wraps in a code span every `@name` that is not an allowed user: `@all`, `@here`, a group, an
/// unknown name. Where a backtick cannot be written (a link destination, after a backslash,
/// next to stray backticks) the `@` is encoded or broken instead; in raw HTML and math every
/// `@` is broken.
pub fn defuse(text: &str, allowed: &BTreeSet<String>) -> String {
    let text = &break_literal(text);
    let spans = mention_spans(text);
    if spans.is_empty() {
        return text.to_owned();
    }
    let code = code_ranges(text);
    let dests = destination_ranges(text);
    // A backtick that is not part of code is literal: one we add could pair with it.
    let stray = text
        .char_indices()
        .any(|(i, c)| c == '`' && !inside(&code, i));
    let mut out = String::with_capacity(text.len() + 8);
    let mut at = 0;
    for span in spans {
        if is_allowed(&span, allowed) {
            continue;
        }
        let word = &text[span.start..span.end];
        out.push_str(&text[at..span.start]);
        let backslashes = text[..span.start]
            .chars()
            .rev()
            .take_while(|c| *c == '\\')
            .count();
        if inside(&dests, span.start) {
            out.push_str("%40");
            out.push_str(&word[1..]);
        } else if span.open
            || backslashes % 2 == 1
            || stray
            || text[..span.start].ends_with('`')
            || text[span.end..].starts_with('`')
        {
            out.push('@');
            out.push(ZWSP);
            out.push_str(&word[1..]);
        } else {
            out.push('`');
            out.push_str(word);
            out.push('`');
        }
        at = span.end;
    }
    out.push_str(&text[at..]);
    out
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

/// The user and space references mentioned in `neutral`.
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

fn replace_tokens(neutral: &str, lk: &Lookups) -> String {
    let mut out = String::with_capacity(neutral.len());
    let mut at = 0;
    for_each_token(neutral, |range, t| {
        out.push_str(&neutral[at..range.start]);
        match t {
            // A tracker has no broadcast: the word is shown, and pings nobody.
            MentionToken::Here => out.push_str("`@here`"),
            MentionToken::User(r) | MentionToken::Bot(r) => match lk.users.get(r) {
                Some(name) => {
                    out.push('@');
                    out.push_str(name);
                }
                None => out.push_str("[unknown user]"),
            },
            MentionToken::Space(r) => match lk.spaces.get(r) {
                Some(path) => out.push_str(path),
                None => out.push_str("[unknown project]"),
            },
        }
        at = range.end;
    });
    out.push_str(&neutral[at..]);
    out
}

/// Neutral text → what is posted on GitLab.
pub fn render_text(neutral: &str, lk: &Lookups) -> String {
    let named = replace_tokens(neutral, lk);
    let mut allowed = lk.allowed.clone();
    allowed.extend(lk.users.values().map(|u| u.to_ascii_lowercase()));
    let out = quick_actions(&defuse(&decode_at_entities(&named), &allowed));
    if is_safe(&out) {
        return out;
    }
    tracing::warn!("converted GitLab text failed the safety re-check; posting it as plain text");
    quick_actions(&as_plain_text(&named, &allowed))
}

/// A character of the private use area: it stands for the zero-width space while the text is
/// escaped, which would drop the space itself.
const MARK: char = '\u{E000}';

/// `text` escaped so that GitLab shows it as written. Names are broken **before** the escaping,
/// which would otherwise split `ann-team` into a live `@ann` and `\-team`; and after the text
/// is cleaned of invisible characters, which could otherwise put a broken name together again.
fn as_plain_text(text: &str, allowed: &BTreeSet<String>) -> String {
    let clean = aurora_core::sanitize::block(&text.replace(MARK, ""), usize::MAX);
    let broken = break_every_mention(&clean, allowed, MARK);
    let data = aurora_core::sanitize::markdown_as_data(&broken, usize::MAX);
    aurora_core::sanitize::break_preview_urls(&data).replace(MARK, &ZWSP.to_string())
}

/// The last check (`13 §4.3`): no image, no image opener outside code, no link or HTML
/// reference outside `http`/`https`/`mailto`, and no link whose label names another host than
/// its destination without the core's note.
pub fn is_safe(text: &str) -> bool {
    let mut in_code = false;
    // The destination, the displayed label and the end of the link being read.
    let mut link: Option<(String, String, usize)> = None;
    for (e, r) in Parser::new_ext(text, options()).into_offset_iter() {
        match e {
            Event::Start(Tag::CodeBlock(_)) => in_code = true,
            Event::End(TagEnd::CodeBlock) => in_code = false,
            Event::Start(Tag::Image { .. }) => return false,
            Event::Start(Tag::Link {
                dest_url,
                link_type,
                ..
            }) => {
                if link_type == LinkType::Email {
                    continue;
                }
                if !aurora_core::sanitize::allowed_link_scheme(&dest_url) {
                    return false;
                }
                link = Some((dest_url.to_string(), String::new(), r.end));
            }
            Event::End(TagEnd::Link) => {
                if let Some((dest, label, end)) = link.take()
                    && let Some(host) = aurora_core::sanitize::link_host_lie(&label, &dest)
                    && !text[end..].starts_with(&format!(" (→ {host})"))
                {
                    return false;
                }
            }
            Event::Code(c) => {
                if let Some((_, label, _)) = &mut link {
                    label.push_str(&c);
                }
            }
            Event::Text(t) => {
                if let Some((_, label, _)) = &mut link {
                    label.push_str(&t);
                }
                if !in_code && text[r].contains("![") {
                    return false;
                }
            }
            Event::Html(h) | Event::InlineHtml(h) if !in_code && !html_is_safe(&h) => {
                return false;
            }
            Event::InlineMath(_) | Event::DisplayMath(_) if text[r.clone()].contains("![") => {
                return false;
            }
            _ => {}
        }
    }
    true
}

/// Raw HTML GitLab would render: nothing that loads (`<img>`, `src=`), no `href` outside the
/// allowed schemes.
fn html_is_safe(html: &str) -> bool {
    let l = html.to_ascii_lowercase();
    if l.contains("![") || l.contains("<img") {
        return false;
    }
    if !attribute_values(&l, "src").is_empty() || !attribute_values(&l, "srcset").is_empty() {
        return false;
    }
    attribute_values(&l, "href").iter().all(|value| {
        ["http://", "https://", "mailto:"]
            .iter()
            .any(|s| value.starts_with(s))
    })
}

/// What follows every `name=` in `html`, quotes stripped.
fn attribute_values<'a>(html: &'a str, name: &str) -> Vec<&'a str> {
    html.match_indices(name)
        .filter_map(|(i, _)| {
            let after = html[i + name.len()..].trim_start().strip_prefix('=')?;
            Some(after.trim_start().trim_start_matches(['"', '\'']))
        })
        .collect()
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
