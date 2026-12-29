//! Template summaries: `approvals.<tool>` (docs/09 §3.4) with the core decoders (§5).
//!
//! Every value is derived from the request only (never from credentials). A field whose
//! value cannot be produced (missing, decode failure, truncated body, forbidden header)
//! is omitted; partial values are never shown. The result is clamped/sanitized.

use crate::block::{self, BlockText, Budget, unseen};
use crate::{ApprovalSummary, SummaryField, SummarySource, TOO_LONG, TextBlock};
use aurora_core::limits::{CARD_FIND_VALUES_MAX, SUMMARY_TEXT_MAX, SUMMARY_VALUE_MAX};
use aurora_policy::json::{self, Lookup, Node};
use aurora_policy::push::{PushUpdates, RefKind};
use aurora_registry::manifest::lookup::{HINT_PREFIX, HeadingPart, Piece, parse_heading};
use aurora_registry::manifest::{
    Approval, Decoder, FilePath, FileWarnings, Find, GraphqlSelect, Inject, LookupVar, Source,
    SuggestionSource, SummaryField as CardField, normalized_file_path, repository, tail_match,
};
use aurora_registry::template::{Ns, Part};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use mail_parser::{HeaderValue, MessageParser};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use std::collections::BTreeMap;

/// Everything but RFC 3986 unreserved characters.
const LINK_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Everything the template summarizer may look at.
#[derive(Clone, Copy)]
pub struct Input<'a> {
    /// The request method, read by a `method` row.
    pub method: &'a str,
    pub host: &'a str,
    /// (D-231, D-467) The base path of the matched self-hosted registration (`/sub`), validated
    /// at registration; `None` for every other request. `{request.host}` in a link renders
    /// `host` + this. `path` below stays the app path.
    pub base_path: Option<&'a str>,
    /// Request path (already redacted by the caller), without query.
    pub path: &'a str,
    pub query: Option<&'a str>,
    /// Case-insensitive lookup of a request header value.
    pub header: &'a dyn Fn(&str) -> Option<String>,
    pub body_prefix: &'a [u8],
    /// The body is longer than `body_prefix`.
    pub truncated: bool,
    /// Hosts the app declares (`hosts`), for link validation.
    pub declared_hosts: &'a [&'a str],
    /// `about.web_hosts`.
    pub web_hosts: &'a [String],
    /// Header names set by the matched host's inject mechanisms (never shown).
    pub injected_headers: &'a [String],
    /// (P6-CARD-1) The app path as received (not redacted). Lookup variables read it (they must
    /// match a strict pattern and are never shown); a field's `at` is held against it, and the
    /// `repository` and `tail_segment` sources show their parts of it as it has them. Equals
    /// `path` when nothing is redacted.
    pub raw_path: &'a str,
    /// (P6-CARD-1) What the gateway read for the entry's lookups, by lookup name. The template
    /// stays pure and synchronous: it never reads anything itself. A lookup missing from the
    /// map shows as "not verified".
    pub lookups: &'a LookupResults,
    /// (P6-CARD-3) What the caller stated in its context header, by name, unchecked: a lookup's
    /// `get` uses a value only when it matches the hint's declared pattern, and no card shows
    /// one.
    pub hints: &'a Hints,
    /// (P6-GL2-3, SEC-199) The update list of a `git push`, as the gateway read it for the
    /// matching (`aurora_registry::identify::read_push`); `None` for a request that is not one.
    /// The `push_updates` source shows it; the engine never reads the body for it.
    pub push: Option<&'a PushUpdates>,
}

/// The fixed last line of a push card.
pub const PUSH_FIXED_LINE: &str = "A forced update looks like any update; no file is shown.";

/// In a mail's To, Cc or Bcc line: somebody whose address the parser refuses.
const UNREADABLE_RECIPIENT: &str = "(a recipient that cannot be read)";

/// (P6-GL2-3, SEC-199) The lines a push card lists: one per command in the list's order, then
/// the fixed line. A list not read for certain (or none given) says so instead of the
/// commands. Names are as pushed: they hold no character that could mislead (the reader
/// refuses a name that does).
#[must_use]
pub fn push_lines(push: Option<&PushUpdates>) -> Vec<String> {
    let mut lines: Vec<String> = match push {
        Some(PushUpdates::Read { commands }) if commands.is_empty() => {
            vec!["No branch or tag is changed.".to_owned()]
        }
        Some(PushUpdates::Read { commands }) => commands
            .iter()
            .map(|c| match c.kind {
                RefKind::Create => format!("created {}", c.name),
                RefKind::Delete => format!("deleted {}", c.name),
                RefKind::Update if c.is_tag() => format!("moved {} to another commit", c.name),
                RefKind::Update => format!("updated {}", c.name),
            })
            .collect(),
        Some(PushUpdates::Unreadable) | None => {
            vec!["The branches and tags this push changes could not be read.".to_owned()]
        }
    };
    lines.push(PUSH_FIXED_LINE.to_owned());
    lines
}

/// (P6-GL2-3) How many refs the card of `a` would list, when it has a `push_updates` field and
/// the list was read for certain: a list that could not be read is not counted.
fn push_refs(a: &Approval, inp: &Input<'_>) -> Option<usize> {
    if !a
        .fields
        .iter()
        .any(|f| matches!(f.source, Source::PushUpdates) && on_card(f, inp))
    {
        return None;
    }
    match inp.push {
        Some(PushUpdates::Read { commands }) => Some(commands.len()),
        _ => None,
    }
}

/// (P6-CARD-3) The context hints of a request.
pub type Hints = BTreeMap<String, String>;

/// The hints of a request that states none.
#[must_use]
pub fn no_hints() -> &'static Hints {
    static NONE: Hints = BTreeMap::new();
    &NONE
}

/// (P6-CARD-1) Why a looked-up value is not shown. A closed list, so a card never carries text
/// an upstream chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotVerified {
    /// Not sent or not answered: no connection, a value of the request out of its pattern, the
    /// destination refused, the answer was not JSON, the limit of reads was reached.
    Unreadable,
    TimedOut,
    /// The app answered with a status other than 200.
    Error,
    /// The answer has no value at the declared place.
    Missing,
    TooLarge,
    /// (P6-CARD-3) The request does not state, validly, where to look (a context hint).
    NoContext,
    /// (P6-CARD-3) The whole list was read and the value the request names is not in it.
    NotFound,
    /// (P6-CARD-3) It is in the list, and the app says it is no longer open.
    NotOpen,
    /// (P6-CARD-3) The list is longer than the pages a card reads.
    TooMany,
    /// (P6-CARD-4) The text was read and is longer than a card shows whole.
    TooLong,
}

impl NotVerified {
    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            Self::Unreadable => "could not be read",
            Self::TimedOut => "timed out",
            Self::Error => "the app answered with an error",
            Self::Missing => "the answer did not contain the value",
            Self::TooLarge => "the answer was too large",
            Self::NoContext => "the request did not say where to look",
            Self::NotFound => "it was not found there",
            Self::NotOpen => "the app says it is no longer open",
            Self::TooMany => "the list was too long to search",
            Self::TooLong => "too large",
        }
    }
}

/// (P6-CARD-1) What one lookup gave: the values of its `take`s (not yet clamped for the card),
/// or why none are shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupResult {
    Verified(BTreeMap<String, String>),
    NotVerified(NotVerified),
    /// (P6-CARD-3) A `find` lookup that read its list: one entry per value the request names,
    /// in the request's order, none left out.
    Each(Vec<Found>),
}

/// (P6-CARD-3) What a `find` lookup gave for one value the request names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The value, which matched the lookup's pattern.
    pub wanted: String,
    pub result: Result<BTreeMap<String, String>, NotVerified>,
}

pub type LookupResults = BTreeMap<String, LookupResult>;

/// The map of an entry without lookups.
#[must_use]
pub fn no_lookups() -> &'static LookupResults {
    static NONE: LookupResults = BTreeMap::new();
    &NONE
}

/// Whether the field is on the card of this request: its `at`, when it has one, is how the
/// request's path ends.
fn on_card(f: &CardField, inp: &Input<'_>) -> bool {
    f.at.as_deref()
        .is_none_or(|at| tail_match(at, inp.raw_path).is_some())
}

/// The sources of every field on the request's card and of every lookup variable of the entry:
/// all of them are read from the request, so all of them are subject to the same doubts about
/// its readings.
fn sources<'a>(a: &'a Approval, inp: &'a Input<'_>) -> impl Iterator<Item = &'a Source> {
    a.fields
        .iter()
        .filter(|f| on_card(f, inp))
        .map(|f| &f.source)
        .chain(
            a.lookups
                .values()
                .flat_map(|l| l.vars.values().chain(l.find.as_ref().map(|f| &f.wanted)))
                .map(|v| &v.source),
        )
}

/// A source whose value must not be used because the request has two readings of it.
fn source_hidden(s: &Source, doubt: bool, form_doubt: bool, query_doubt: bool) -> bool {
    match s {
        Source::Body { steps } => doubt || (form_doubt && form_first(steps)),
        Source::Query { .. } => query_doubt,
        _ => false,
    }
}

/// How a card shows one value.
enum Shown {
    /// One line.
    Line {
        text: String,
        /// Characters that cannot be seen are written out in it.
        hidden: bool,
    },
    /// (P6-CARD-4) A quoted text over several lines, or too long for one: shown whole.
    Block {
        text: BlockText,
        heading: Option<String>,
    },
}

/// One row a lookup field puts on the card.
struct LookupRow {
    label: String,
    /// The value as the answer has it and as the card shows it, or why none is shown.
    value: Result<(String, Shown), NotVerified>,
}

/// The value of `take` among `values`: as the answer has it and as a card shows it.
fn taken(
    a: &Approval,
    lookup: &str,
    f: &CardField,
    take: &str,
    values: &BTreeMap<String, String>,
) -> Result<(String, Shown), NotVerified> {
    let raw = values.get(take).ok_or(NotVerified::Missing)?;
    let quoted = a
        .lookups
        .get(lookup)
        .is_some_and(|l| l.quoted.contains(take));
    let shown = if quoted {
        match quoted_line(raw) {
            Some((text, hidden)) => Shown::Line { text, hidden },
            None => Shown::Block {
                text: block::block_text(raw),
                heading: f.heading.as_deref().and_then(|h| heading(h, values)),
            },
        }
    } else {
        let text = aurora_core::sanitize::one_line(raw, SUMMARY_VALUE_MAX);
        if text.is_empty() {
            return Err(NotVerified::Missing);
        }
        Shown::Line {
            text,
            hidden: false,
        }
    };
    Ok((raw.clone(), shown))
}

/// (P6-CARD-4) A field's `heading` over the values of its lookup: one line in which nothing
/// that cannot be seen is dropped. `None` when a value it names is missing.
fn heading(spec: &str, values: &BTreeMap<String, String>) -> Option<String> {
    let mut out = String::new();
    for part in parse_heading(spec)? {
        match part {
            HeadingPart::Words(w) => out.push_str(&w),
            HeadingPart::Take(t) => {
                for c in values.get(&t)?.chars() {
                    if c == '\n' || c == '\r' || c == '\t' || unseen(c) {
                        out.push_str(&format!("\\u{{{:X}}}", u32::from(c)));
                    } else {
                        out.push(c);
                    }
                }
            }
        }
    }
    Some(aurora_core::sanitize::one_line(&out, SUMMARY_VALUE_MAX))
}

/// Every row the looked-up fields put on the card, in card order. The fields of a `find`
/// lookup stand together where its first field is declared and are repeated for each value the
/// request names, which their labels then say.
fn lookup_rows(a: &Approval, results: &LookupResults, lookup: &str) -> Vec<LookupRow> {
    let fields = a.fields.iter().filter_map(|f| match &f.source {
        Source::Lookup { lookup: l, take } if l == lookup => Some((f, take)),
        _ => None,
    });
    let find = a.lookups.get(lookup).is_some_and(|l| l.find.is_some());
    let whole = |why: NotVerified| {
        fields
            .clone()
            .map(|(f, _)| LookupRow {
                label: f.label.clone(),
                value: Err(why),
            })
            .collect()
    };
    match results.get(lookup) {
        Some(LookupResult::Verified(values)) if !find => fields
            .clone()
            .map(|(f, take)| LookupRow {
                label: f.label.clone(),
                value: taken(a, lookup, f, take, values),
            })
            .collect(),
        Some(LookupResult::Each(items)) if find && !items.is_empty() => items
            .iter()
            .flat_map(|item| {
                fields.clone().map(|(f, take)| LookupRow {
                    label: format!("{} ({})", f.label, item.wanted),
                    value: match &item.result {
                        Ok(values) => taken(a, lookup, f, take, values),
                        Err(why) => Err(*why),
                    },
                })
            })
            .collect(),
        Some(LookupResult::NotVerified(why)) => whole(*why),
        // No result, or one of the wrong shape for the declaration.
        _ => whole(NotVerified::Unreadable),
    }
}

/// The rows of every lookup the card shows, by lookup in card order, with the blocks that do
/// not fit the card's `room` turned into "not verified: too large". Looked-up texts take their
/// room first.
fn card_rows<'a>(
    a: &'a Approval,
    results: &LookupResults,
    room: &mut Budget,
) -> Vec<(&'a str, Vec<LookupRow>)> {
    shown_lookups(a)
        .into_iter()
        .map(|l| {
            let mut rows = lookup_rows(a, results, l);
            for r in &mut rows {
                if let Ok((_, Shown::Block { text, .. })) = &r.value
                    && !room.take(&text.text)
                {
                    r.value = Err(NotVerified::TooLong);
                }
            }
            (l, rows)
        })
        .collect()
}

/// The lookups the card's fields name, in the order their first field is declared.
fn shown_lookups(a: &Approval) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for f in &a.fields {
        if let Source::Lookup { lookup, .. } = &f.source
            && !out.contains(&lookup.as_str())
        {
            out.push(lookup);
        }
    }
    out
}

/// What the looked-up rows of the card say: each value as the answer has it (so a difference a
/// card would cut off still counts), or `None` for "not verified" whatever the reason (an
/// approver who accepted an unverified card accepted the state, not the cause). Equal keys mean
/// the card would say the same about the same things.
#[must_use]
pub fn lookup_keys(a: &Approval, results: &LookupResults) -> Vec<Option<String>> {
    card_rows(a, results, &mut Budget::default())
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .map(|r| r.value.ok().map(|(raw, _)| raw))
        .collect()
}

/// Whether any lookup row of the card is not verified.
#[must_use]
pub fn any_unverified(a: &Approval, results: &LookupResults) -> bool {
    lookup_keys(a, results).iter().any(Option::is_none)
}

/// (P6-CARD-4) Whether every row of the card that is not verified is so only because its text
/// does not fit a card (and at least one is).
#[must_use]
pub fn only_too_long(a: &Approval, results: &LookupResults) -> bool {
    let whys: Vec<NotVerified> = card_rows(a, results, &mut Budget::default())
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .filter_map(|r| r.value.err())
        .collect();
    !whys.is_empty() && whys.iter().all(|w| *w == NotVerified::TooLong)
}

/// (P6-CARD-3) A quoted looked-up value of one line: text somebody on the platform typed and
/// the request acts on, so nothing of it may change or vanish on the card unsaid. It stands
/// between quotes with line breaks, tabs, quotes and backslashes escaped, each space of a run
/// written `·` (the card collapses runs of spaces) and every invisible character written
/// `\u{…}`. `None` for a text of several lines or one that does not fit one card value: it is
/// shown as a block instead (P6-CARD-4), never cut. Never more than `SUMMARY_VALUE_MAX`
/// characters, and nothing in it that the card's clamp would change.
#[must_use]
pub fn quoted_value(raw: &str) -> Option<String> {
    quoted_line(raw).map(|(text, _)| text)
}

/// [`quoted_value`], and whether it writes invisible characters out.
fn quoted_line(raw: &str) -> Option<(String, bool)> {
    if raw.is_empty() {
        return Some(("\"\" (empty)".to_owned(), false));
    }
    if block::has_lines(raw) {
        return None;
    }
    let chars: Vec<char> = raw.chars().collect();
    let mut pieces: Vec<String> = Vec::with_capacity(chars.len());
    let (mut hidden, mut runs) = (false, false);
    for (i, c) in chars.iter().copied().enumerate() {
        let run = c == ' '
            && ((i > 0 && chars[i - 1] == ' ') || chars.get(i + 1).is_some_and(|n| *n == ' '));
        pieces.push(match c {
            ' ' if run => {
                runs = true;
                "·".to_owned()
            }
            '"' => "\\\"".to_owned(),
            '\\' => "\\\\".to_owned(),
            '\n' => "\\n".to_owned(),
            '\t' => "\\t".to_owned(),
            '\r' => "\\r".to_owned(),
            // A real `·` is written out, so one on the card always means a space.
            '·' => "\\u{B7}".to_owned(),
            c if unseen(c) => {
                hidden = true;
                format!("\\u{{{:X}}}", u32::from(c))
            }
            c => c.to_string(),
        });
    }
    let mut note = String::new();
    if hidden {
        note.push_str("HAS HIDDEN CHARACTERS. ");
    }
    if runs {
        note.push_str("(· = space) ");
    }
    let body: String = pieces.concat();
    let whole = format!("{note}\"{body}\"");
    (whole.chars().count() <= SUMMARY_VALUE_MAX).then_some((whole, hidden))
}

/// One read the gateway is to make for a card: the lookup's name and the path (and query) of the
/// held request's app that it reads, or why it cannot be asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedLookup {
    pub name: String,
    /// The app path with its query, `/…`; the caller puts the instance base path before it.
    /// A `find` lookup's pages add their parameters to it (`lookup::page_target`).
    pub target: Result<String, NotVerified>,
    /// (P6-CARD-3) For a `find` lookup that can be asked: the values the request names.
    pub wanted: Vec<String>,
}

/// The reads an entry's lookups call for, in declared order. A variable that the request does
/// not carry, carries twice or in doubt, or whose value does not match its pattern, makes that
/// lookup `Err(Unreadable)`: nothing is sent for it.
#[must_use]
pub fn plan_lookups(a: &Approval, inp: &Input<'_>) -> Vec<PlannedLookup> {
    use aurora_registry::manifest::lookup::{VarPattern, parse_get, render_get};
    if a.lookups.is_empty() {
        return Vec::new();
    }
    let doubt = body_doubt(a, inp).is_some();
    let (query_doubt, form_doubt) = params_in_doubt(a, inp);
    // The raw path where the card's own `path` is the redacted one.
    let raw = Input {
        path: inp.raw_path,
        ..*inp
    };
    a.lookups
        .iter()
        .map(|(name, l)| {
            let target = (|| {
                let names: Vec<&str> = l.vars.keys().map(String::as_str).collect();
                let hinted: Vec<&str> = a.hints.keys().map(String::as_str).collect();
                let pieces =
                    parse_get(&l.get, &names, &hinted).map_err(|_| NotVerified::Unreadable)?;
                let mut values = BTreeMap::new();
                // (P6-CARD-3) A hint the `get` uses must be stated and match its pattern.
                for p in &pieces {
                    let Piece::Var(place) = p else { continue };
                    let Some(h) = place.strip_prefix(HINT_PREFIX) else {
                        continue;
                    };
                    let decl = a.hints.get(h).ok_or(NotVerified::Unreadable)?;
                    let pat = VarPattern::parse(&decl.pattern).ok_or(NotVerified::Unreadable)?;
                    let value = inp
                        .hints
                        .get(h)
                        .filter(|v| pat.matches(v))
                        .ok_or(NotVerified::NoContext)?;
                    values.insert(place.clone(), value.clone());
                }
                for (v, var) in &l.vars {
                    if matches!(var.source, Source::Lookup { .. })
                        || source_hidden(&var.source, doubt, form_doubt, query_doubt)
                    {
                        return Err(NotVerified::Unreadable);
                    }
                    let pat = VarPattern::parse(&var.pattern).ok_or(NotVerified::Unreadable)?;
                    let value = source_value(&var.source, &raw).ok_or(NotVerified::Unreadable)?;
                    if !pat.matches(&value) {
                        return Err(NotVerified::Unreadable);
                    }
                    values.insert(v.clone(), value);
                }
                let wanted = match &l.find {
                    None => Vec::new(),
                    Some(f) => {
                        if source_hidden(&f.wanted.source, doubt, form_doubt, query_doubt) {
                            return Err(NotVerified::Unreadable);
                        }
                        wanted_values(&f.wanted, &raw).ok_or(NotVerified::Unreadable)?
                    }
                };
                let target = render_get(&pieces, &values).ok_or(NotVerified::Unreadable)?;
                Ok((target, wanted))
            })();
            let (target, wanted) = match target {
                Ok((t, w)) => (Ok(t), w),
                Err(why) => (Err(why), Vec::new()),
            };
            PlannedLookup {
                name: name.clone(),
                target,
                wanted,
            }
        })
        .collect()
}

/// (P6-CARD-3) The values the request names for a `find`: one value of the request, or every
/// element of one JSON list of its body (a `json` step ending in `/*`). `None` unless there are
/// between one and `CARD_FIND_VALUES_MAX` and each matches the pattern: a card never looks for
/// fewer values than the request carries.
fn wanted_values(w: &LookupVar, inp: &Input<'_>) -> Option<Vec<String>> {
    use aurora_registry::manifest::lookup::VarPattern;
    let pat = VarPattern::parse(&w.pattern)?;
    let list = match &w.source {
        Source::Body { steps } => match steps.as_slice() {
            [Decoder::Json(p)] => p.strip_suffix("/*"),
            _ => None,
        },
        _ => None,
    };
    let out: Vec<String> = match list {
        Some(prefix) => {
            if inp.truncated {
                return None;
            }
            let doc = json::parse(inp.body_prefix)?;
            let Lookup::Found(Node::Array(items)) = doc.lookup(prefix) else {
                return None;
            };
            items
                .iter()
                .map(|n| match n {
                    Node::Scalar(v) => scalar_text(v),
                    Node::Array(_) | Node::Object(_) => None,
                })
                .collect::<Option<_>>()?
        }
        None => vec![source_value(&w.source, inp)?],
    };
    ((1..=CARD_FIND_VALUES_MAX).contains(&out.len()) && out.iter().all(|v| pat.matches(v)))
        .then_some(out)
}

/// What `lookup` takes from the answer `body` (a 200): each pointer must lead to one scalar with
/// one reading, else the whole lookup is not verified (a card never shows some values of an
/// answer it could not read as a whole). The values are as the answer has them; the card clamps.
#[must_use]
pub fn read_takes(l: &aurora_registry::manifest::Lookup, body: &[u8]) -> LookupResult {
    read_takes_with(l, body, scalar_text)
}

/// (FIX-380, C-1281) What a condition's lookup takes: as [`read_takes`], but each value keeps its
/// JSON type in front (`string:`, `number:`, `boolean:`), so that two values compare equal only
/// when both type and text are the same (`5` is not `"5"`). The tag never leaves the gateway.
#[must_use]
pub fn read_typed_takes(l: &aurora_registry::manifest::Lookup, body: &[u8]) -> LookupResult {
    read_takes_with(l, body, |v| {
        let kind = match v {
            serde_json::Value::String(_) => "string",
            serde_json::Value::Number(_) => "number",
            serde_json::Value::Bool(_) => "boolean",
            _ => return None,
        };
        // An empty or blank text is no value at all (as for a card), never one that is "equal".
        scalar_text(v)
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("{kind}:{t}"))
    })
}

fn read_takes_with(
    l: &aurora_registry::manifest::Lookup,
    body: &[u8],
    text_of: fn(&serde_json::Value) -> Option<String>,
) -> LookupResult {
    // A `find` lookup is read page by page ([`FindRead`]), never as one answer.
    if l.find.is_some() {
        return LookupResult::NotVerified(NotVerified::Unreadable);
    }
    let Some(doc) = json::parse(body) else {
        return LookupResult::NotVerified(NotVerified::Unreadable);
    };
    let mut out = BTreeMap::new();
    for (name, pointer) in &l.take {
        match nodes_at(&doc, pointer, false) {
            Err(TwoReadings) => return LookupResult::NotVerified(NotVerified::Unreadable),
            Ok(nodes) => {
                let value = nodes
                    .first()
                    .and_then(|n| n.value().ok())
                    .and_then(|v| text_of(&v))
                    .filter(|t| !t.trim().is_empty());
                match value {
                    Some(v) => {
                        out.insert(name.clone(), v);
                    }
                    None => return LookupResult::NotVerified(NotVerified::Missing),
                }
            }
        }
    }
    LookupResult::Verified(out)
}

/// (FIX-380, C-1281) What a tool's condition decided for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionOutcome {
    Passed,
    /// Refused: the package's `refusal` words, and, when a read that could not be verified is
    /// the cause, why. Nothing read from the app is carried.
    Refused {
        refusal: String,
        not_verified: Option<NotVerified>,
    },
}

/// (FIX-380, C-1281) Judges a condition from what its lookups gave (read with
/// [`read_typed_takes`]): every lookup must be verified, and in every `require` both sides must
/// be present and exactly equal (same JSON type, same text). Two absent values are never equal.
/// Anything else refuses, with the words of the first `require` that is not met.
#[must_use]
pub fn check_condition(
    c: &aurora_registry::manifest::Condition,
    results: &LookupResults,
) -> ConditionOutcome {
    let value = |side: &str| -> Option<&String> {
        let (lookup, take) = side.split_once('.')?;
        match results.get(lookup)? {
            LookupResult::Verified(v) => v.get(take),
            LookupResult::NotVerified(_) | LookupResult::Each(_) => None,
        }
    };
    let why = |side: &str| -> Option<NotVerified> {
        let (lookup, _) = side.split_once('.')?;
        match results.get(lookup) {
            Some(LookupResult::NotVerified(w)) => Some(*w),
            Some(LookupResult::Each(_)) | None => Some(NotVerified::Unreadable),
            Some(LookupResult::Verified(_)) => None,
        }
    };
    // A condition that requires nothing is no condition the linter lets through; never "passed".
    if c.require.is_empty() {
        return ConditionOutcome::Refused {
            refusal: String::new(),
            not_verified: Some(NotVerified::Unreadable),
        };
    }
    for r in &c.require {
        let [a, b] = &r.equal;
        let met = matches!((value(a), value(b)), (Some(x), Some(y)) if x == y);
        if !met {
            return ConditionOutcome::Refused {
                refusal: r.refusal.clone(),
                not_verified: why(a).or_else(|| why(b)),
            };
        }
    }
    // A lookup that failed but that no comparison used cannot happen in a linted package;
    // still, nothing unverified is let through.
    if let Some((_, w)) = results.iter().find_map(|(n, r)| match r {
        LookupResult::NotVerified(w) => Some((n, *w)),
        _ => None,
    }) {
        return ConditionOutcome::Refused {
            refusal: c
                .require
                .first()
                .map(|r| r.refusal.clone())
                .unwrap_or_default(),
            not_verified: Some(w),
        };
    }
    ConditionOutcome::Passed
}

/// (P6-CARD-3) The reading of a `find` lookup, one page at a time: the gateway and the fixture
/// runner feed it the pages they got and ask for the next until it is over.
pub struct FindRead<'a> {
    lookup: &'a aurora_registry::manifest::Lookup,
    find: &'a Find,
    wanted: &'a [String],
    found: BTreeMap<String, Result<BTreeMap<String, String>, NotVerified>>,
    ended: bool,
}

impl<'a> FindRead<'a> {
    /// `None` for a lookup without `find`, or with nothing to look for.
    #[must_use]
    pub fn new(
        lookup: &'a aurora_registry::manifest::Lookup,
        wanted: &'a [String],
    ) -> Option<Self> {
        let find = lookup.find.as_ref().filter(|_| !wanted.is_empty())?;
        Some(Self {
            lookup,
            find,
            wanted,
            found: BTreeMap::new(),
            ended: false,
        })
    }

    /// Reads one page (a 200's body). `true`: nothing more is to be read (every value is
    /// found, or the list is over).
    ///
    /// # Errors
    /// The page is not a list that can be read one way: the whole lookup is not verified.
    pub fn page(&mut self, body: &[u8]) -> Result<bool, NotVerified> {
        let doc = json::parse(body).ok_or(NotVerified::Unreadable)?;
        let (listed, elements) =
            elements_of(&doc, &self.find.each).ok_or(NotVerified::Unreadable)?;
        if listed == 0 {
            self.ended = true;
            return Ok(true);
        }
        for (element, at) in elements {
            let Some(id) = one_scalar(element, &self.find.by)? else {
                continue;
            };
            let Some(id) = scalar_text(&id) else { continue };
            if !self.wanted.contains(&id) {
                continue;
            }
            let result = self.element(&doc, element, &at);
            match self.found.get(&id) {
                None => {
                    self.found.insert(id, result);
                }
                // The list moved while it was read and shows the same element again.
                Some(was) if *was == result => {}
                // Two elements answer to one value and differ: neither is "the" one.
                Some(_) => {
                    self.found.insert(id, Err(NotVerified::Unreadable));
                }
            }
        }
        Ok(self.wanted.iter().all(|w| self.found.contains_key(w)))
    }

    /// What the card takes of one found element (`at`: the indexes of `each`'s `*` steps).
    fn element(
        &self,
        doc: &Node,
        element: &Node,
        at: &[usize],
    ) -> Result<BTreeMap<String, String>, NotVerified> {
        for p in &self.find.require_true {
            if one_scalar(element, p)? != Some(serde_json::Value::Bool(true)) {
                return Err(NotVerified::NotOpen);
            }
        }
        let mut out = BTreeMap::new();
        for (name, pointer) in &self.lookup.take {
            let mut index = at.iter();
            let mut concrete = String::new();
            for step in pointer.split('/').skip(1) {
                concrete.push('/');
                if step == "*" {
                    let i = index.next().ok_or(NotVerified::Unreadable)?;
                    concrete.push_str(&i.to_string());
                } else {
                    concrete.push_str(step);
                }
            }
            let value = one_scalar(doc, &concrete)?
                .and_then(|v| scalar_text(&v))
                // An empty quoted text is a value (nothing); elsewhere blank is no value.
                .filter(|t| self.lookup.quoted.contains(name) || !t.trim().is_empty())
                .ok_or(NotVerified::Missing)?;
            out.insert(name.clone(), value);
        }
        Ok(out)
    }

    /// The result once reading stops: after `page` said it is over, or at the page cap, where
    /// what was not found is "the list was too long to search".
    #[must_use]
    pub fn finish(self) -> LookupResult {
        let missing = if self.ended {
            NotVerified::NotFound
        } else {
            NotVerified::TooMany
        };
        LookupResult::Each(
            self.wanted
                .iter()
                .map(|w| Found {
                    wanted: w.clone(),
                    result: self.found.get(w).cloned().unwrap_or(Err(missing)),
                })
                .collect(),
        )
    }
}

/// The one scalar at `pointer` of `node`; `None` when nothing is there or it is no scalar.
fn one_scalar(node: &Node, pointer: &str) -> Result<Option<serde_json::Value>, NotVerified> {
    match node.lookup(pointer) {
        Lookup::Found(Node::Scalar(v)) => Ok(Some(v.clone())),
        Lookup::Found(_) | Lookup::Missing => Ok(None),
        Lookup::Ambiguous => Err(NotVerified::Unreadable),
    }
}

/// An element a `find` searches, with the indexes the `*` steps of `each` took to reach it.
type Element<'n> = (&'n Node, Vec<usize>);

/// The elements `each` names in one page, and how many entries the page's own list (the one at
/// the first `*`) has. `None` when that is no list, or a name on the way has two readings.
fn elements_of<'n>(doc: &'n Node, each: &str) -> Option<(usize, Vec<Element<'n>>)> {
    let mut at: Vec<Element<'n>> = vec![(doc, Vec::new())];
    let mut listed = None;
    for step in each.split('/').skip(1) {
        let mut next = Vec::new();
        for (node, index) in at {
            if step == "*" {
                if let Node::Array(items) = node {
                    for (i, item) in items.iter().enumerate() {
                        let mut index = index.clone();
                        index.push(i);
                        next.push((item, index));
                    }
                    listed.get_or_insert(items.len());
                } else {
                    // The page's own list must be one; deeper, an element without one holds
                    // nothing to search.
                    listed?;
                }
            } else {
                match node.lookup(&format!("/{step}")) {
                    Lookup::Found(n) => next.push((n, index)),
                    Lookup::Missing => {}
                    Lookup::Ambiguous => return None,
                }
            }
        }
        // No list at the first `*` (nothing led to one) is not an empty list.
        if step == "*" && listed.is_none() {
            return None;
        }
        at = next;
    }
    Some((listed?, at))
}

/// Header names an `inject` list writes (lower-case), to be refused as sources.
#[must_use]
pub fn injected_header_names(inject: &[Inject]) -> Vec<String> {
    inject
        .iter()
        .filter_map(|i| match i {
            Inject::Header { name, .. } | Inject::RemoveHeader(name) => {
                Some(name.to_ascii_lowercase())
            }
            _ => None,
        })
        .collect()
}

/// True when the approval asks for the hook first (`summarize: hook`).
#[must_use]
pub fn wants_hook(a: &Approval) -> bool {
    a.summarize.is_some()
}

/// Template summary for `a`. Falls back to nothing: callers use [`crate::generic`] when
/// there is no template for the tool.
#[must_use]
pub fn summarize(a: &Approval, inp: &Input<'_>) -> ApprovalSummary {
    if a.raw {
        return raw_card(a, inp).0;
    }
    build(a, inp).0
}

/// (P6-GL2-2, SEC-201) The card of a request no route describes: the method, the decoded path,
/// the query pairs as sent and the body, each shown whole, or the request is not asked about.
/// A body is accepted only when absent or JSON (`application/json` or `+json`, UTF-8, no
/// content encoding, no repeated member name at any depth, read in full).
fn raw_card(a: &Approval, inp: &Input<'_>) -> (ApprovalSummary, Option<Unshown>) {
    let mut fields = vec![SummaryField::line("Method", inp.method.to_owned())];
    let mut room = Budget::default();
    let mut hidden = false;
    let mut unshown: Option<Unshown> = None;
    let mut row = |label: &str, value: String, fields: &mut Vec<SummaryField>| {
        let multi = block::has_lines(&value)
            || value.chars().count() > SUMMARY_VALUE_MAX
            || value.chars().any(block::unseen);
        if !multi {
            fields.push(SummaryField::line(label.to_owned(), value));
            return;
        }
        let text = block::block_text(&value);
        if room.take(&text.text) {
            hidden |= text.hidden;
            fields.push(block_field(label.to_owned(), text, None));
        } else {
            unshown.get_or_insert_with(|| Unshown::TooLong(label.to_owned()));
            fields.push(SummaryField::line(label.to_owned(), TOO_LONG));
        }
    };
    // The path as the server reads it: percent-decoded once.
    let path = percent_decode_str(inp.raw_path)
        .decode_utf8_lossy()
        .into_owned();
    row("Path", path, &mut fields);
    // The query pairs as sent, a name given twice shown twice.
    if let Some(q) = inp.query.filter(|q| !q.is_empty()) {
        row(
            "Query",
            q.split('&').collect::<Vec<_>>().join("\n"),
            &mut fields,
        );
    }
    let mut refused: Option<&'static str> = None;
    if inp.truncated {
        refused = Some("the body is too long to be shown whole");
    } else if !inp.body_prefix.is_empty() {
        let media = (inp.header)("content-type")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let (essence, params) = media.split_once(';').unwrap_or((media.as_str(), ""));
        let essence = essence.trim();
        let utf8 = params
            .split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .all(|p| {
                p.strip_prefix("charset=")
                    .is_some_and(|c| c.trim_matches('"') == "utf-8")
            });
        let json_media = essence == "application/json" || essence.ends_with("+json");
        let encoded = (inp.header)("content-encoding")
            .is_some_and(|e| !e.trim().is_empty() && !e.trim().eq_ignore_ascii_case("identity"));
        match (
            json_media && utf8 && !encoded,
            std::str::from_utf8(inp.body_prefix),
        ) {
            (true, Ok(text)) => match json::parse(inp.body_prefix) {
                Some(doc) if !repeats_a_name(&doc) => {
                    let mut shown = false;
                    // A GraphQL request: the document and its variables, each whole.
                    if let Node::Object(members) = &doc
                        && let Some((_, Node::Scalar(serde_json::Value::String(q)))) =
                            members.iter().find(|(k, _)| k == "query")
                        && members.iter().all(|(k, _)| {
                            matches!(
                                k.as_str(),
                                "query" | "variables" | "operationName" | "extensions"
                            )
                        })
                    {
                        row("Document", q.clone(), &mut fields);
                        for (k, v) in members.iter().filter(|(k, _)| k != "query") {
                            row(k, compact(v), &mut fields);
                        }
                        shown = true;
                    }
                    if !shown {
                        row("Body", compact(&doc), &mut fields);
                    }
                    let _ = text;
                }
                _ => refused = Some("the body is not JSON, or names a member twice"),
            },
            _ => refused = Some("the body is not UTF-8 JSON sent as it is"),
        }
    }
    if let Some(why) = refused {
        unshown = Some(Unshown::BodyRefused(why));
    }
    if hidden {
        fields.insert(
            0,
            crate::warning(
                "Some text below has characters that cannot be seen, written out as \\u{…}. Read \
                 it carefully before you approve."
                    .to_owned(),
            ),
        );
    }
    let summary = ApprovalSummary {
        title: a.title.clone(),
        fields,
        text: None,
        link: None,
        group: None,
        source: SummarySource::Template,
        raw: true,
    }
    .clamp();
    (summary, unshown)
}

/// (FIX-331, D-555) Why a value the entry declares `whole` cannot be shown on the card, so
/// that nobody may be asked about the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unshown {
    /// It does not fit the room a card has for blocks; the field's label.
    TooLong(String),
    /// The request cannot be read where it is: too long a body, one with two readings, or
    /// (FIX-331 review) one none of the `whole` values could be read from; the field's label.
    Unread(String),
    /// (P6-GL2-2) A raw card's request has a body the card cannot show whole (a form, a
    /// multipart or compressed body, a repeated member name, one too long): why.
    BodyRefused(&'static str),
    /// (P6-GL2-3, SEC-199) A push's card would list more refs than a card lists: how many.
    TooManyRefs(usize),
}

/// (FIX-331 review) Whether one of the entry's `whole` body values is read the way the receiver
/// reads this body: a JSON value from a body that parses as JSON, a form value from a body sent
/// as a form.
fn whole_body_understood(a: &Approval, inp: &Input<'_>) -> bool {
    a.fields
        .iter()
        .filter(|f| f.whole && on_card(f, inp))
        .any(|f| match &f.source {
            Source::Body { steps } if form_first(steps) => read_as_form(inp),
            Source::Body { steps } => steps
                .iter()
                .rposition(reads_document)
                .is_none_or(|last| unreadable_by(&steps[..=last], inp.body_prefix).is_none()),
            _ => false,
        })
}

/// (FIX-331 review) Whether the entry shows a value of the body whole: the gateway then reads
/// [`aurora_core::limits::APPROVAL_WHOLE_BODY_PEEK`] of the body for its card, not the usual
/// prefix.
#[must_use]
pub fn reads_whole_body(a: &Approval) -> bool {
    a.raw
        || a.fields
            .iter()
            .any(|f| f.whole && matches!(f.source, Source::Body { .. }))
}

/// (FIX-331) Whether the card [`summarize`] builds leaves a `whole` value of the entry
/// unshown.
#[must_use]
pub fn unshown(a: &Approval, inp: &Input<'_>) -> Option<Unshown> {
    if a.raw {
        return raw_card(a, inp).1;
    }
    if let Some(n) = push_refs(a, inp)
        && n > aurora_core::limits::CARD_PUSH_REFS_MAX as usize
    {
        return Some(Unshown::TooManyRefs(n));
    }
    if !a.fields.iter().any(|f| f.whole) {
        return None;
    }
    build(a, inp).1
}

/// The card, and the first `whole` value it cannot show.
fn build(a: &Approval, inp: &Input<'_>) -> (ApprovalSummary, Option<Unshown>) {
    let mut fields: Vec<SummaryField> = Vec::new();
    let mut unshown: Option<Unshown> = None;
    // The approver answers what the card says and the receiver gets the bytes: when anything
    // a field reads has two readings, no value from the body is shown and the card says why.
    let doubt = body_doubt(a, inp);
    let unreadable = unreadable_body(a, inp).is_some();
    // (SEC-186) A name given twice in the address or a form is read first by some receivers
    // and last by others (Rack), or folded from another spelling: none of those values shown.
    let (query_doubt, form_doubt) = params_in_doubt(a, inp);
    if query_doubt {
        fields.push(crate::warning(
            "A name in the address is given twice or in another spelling, so the values this \
             card reads from the address are not shown."
                .to_owned(),
        ));
    }
    if form_doubt && doubt.is_none() {
        fields.push(crate::warning(
            "A name in the form is given twice or in another spelling, so the values this card \
             reads from the form are not shown."
                .to_owned(),
        ));
    }
    if let Some(why) = doubt {
        fields.push(crate::two_readings(why));
    } else if let Some(why) = unreadable_body(a, inp) {
        fields.push(crate::warning(format!(
            "{why}, so the values this card reads from it are not shown."
        )));
    }
    // (P6-CARD-4) The texts the card shows whole share one budget; what the app was asked for
    // takes its room first.
    let mut room = Budget::default();
    let mut looked = card_rows(a, inp.lookups, &mut room);
    // (P6-CARD-1) A field that takes a looked-up value says so when it could not be verified.
    let mut unverified = false;
    // (P6-CARD-4) A text that does not fit the card is not shown at all, and the card says so.
    let mut too_long = false;
    // (P6-CARD-3 review) A text shown with characters written out that a reader would not have
    // seen is said first too.
    let mut hidden = false;
    for f in a.fields.iter().filter(|f| on_card(f, inp)) {
        if let Source::Lookup { lookup, .. } = &f.source {
            // All rows of a lookup stand together, where its first field is declared.
            let rows = looked
                .iter_mut()
                .find(|(l, _)| l == lookup)
                .map(|(_, rows)| std::mem::take(rows))
                .unwrap_or_default();
            for row in rows {
                fields.push(match row.value {
                    Ok((_, Shown::Line { text, hidden: h })) => {
                        hidden |= h;
                        SummaryField::line(row.label, text)
                    }
                    Ok((_, Shown::Block { text, heading })) => {
                        hidden |= text.hidden;
                        block_field(row.label, text, heading)
                    }
                    Err(why) => {
                        too_long |= why == NotVerified::TooLong;
                        unverified |= why != NotVerified::TooLong;
                        SummaryField::line(row.label, format!("not verified: {}", why.text()))
                    }
                });
            }
            continue;
        }
        // (P6-GL2-3, SEC-199) The branches and tags of a push, one line each and the fixed
        // line, shown as one block: all of them, or the card is refused (`unshown`).
        if matches!(f.source, Source::PushUpdates) {
            let text = block::block_text(&push_lines(inp.push).join("\n"));
            if room.take(&text.text) {
                hidden |= text.hidden;
                fields.push(block_field(f.label.clone(), text, None));
            } else {
                unshown.get_or_insert_with(|| Unshown::TooLong(f.label.clone()));
                fields.push(SummaryField::line(f.label.clone(), TOO_LONG));
            }
            continue;
        }
        // (FIX-331, D-555) A value the entry declares `whole` that cannot be read for certain
        // is not one that can be left off: a body read only in part, or one with two readings,
        // refuses the request on every entry (FIX-331 review: not only where the card's
        // lookups are required; a long file next to the message is read by a longer prefix,
        // `APPROVAL_WHOLE_BODY_PEEK`). A body a value's decoder cannot read refuses it where
        // the request must be understood; elsewhere when none of the `whole` values' decoders
        // reads the body (below): a form body is not JSON, and its form value says it.
        if f.whole {
            let blind = match &f.source {
                Source::Body { steps } => {
                    inp.truncated
                        || (unreadable && a.lookup_required)
                        || doubt.is_some()
                        || (form_doubt && form_first(steps))
                }
                Source::Query { .. } => query_doubt,
                // A segment the server could read as another number than it says.
                s @ Source::TailSegment {
                    name_or_number: true,
                    ..
                } => source_value(s, inp).is_none(),
                _ => false,
            };
            if blind {
                unshown.get_or_insert_with(|| Unshown::Unread(f.label.clone()));
            }
        }
        if source_hidden(&f.source, doubt.is_some(), form_doubt, query_doubt) {
            continue;
        }
        let mut value = source_value(&f.source, inp).filter(|v| !v.is_empty());
        // (FIX-338) A `whole` JSON member that is there is shown, an empty one as empty (it
        // may clear what it names), or nobody is asked: nothing of it drops off the card.
        if f.whole {
            match member_shown(&f.source, inp) {
                Member::AsRead => {}
                Member::Empty(say) => value = Some(say.to_owned()),
                Member::Compact(text) => value = Some(text),
                Member::Unread => {
                    unshown.get_or_insert_with(|| Unshown::Unread(f.label.clone()));
                    continue;
                }
                Member::TooLong => {
                    too_long = true;
                    unshown.get_or_insert_with(|| Unshown::TooLong(f.label.clone()));
                    fields.push(SummaryField::line(f.label.clone(), TOO_LONG));
                    continue;
                }
            }
        }
        if let Some(value) = value {
            // (P6-CARD-4) What a request proposes to write is shown whole, as a looked-up text
            // is.
            let long = block::has_lines(&value) || value.chars().count() > SUMMARY_VALUE_MAX;
            // (FIX-338) So is a `whole` value that a line's cleaning would change (a run of
            // spaces, a character nobody sees): the card says what is sent.
            let changed = f.whole && {
                let line = value.strip_suffix('\n').unwrap_or(&value);
                aurora_core::sanitize::one_line(line, usize::MAX) != line
            };
            // (FIX-331, D-555) So is a value the entry declares `whole`.
            fields.push(
                if (f.whole && (long || changed)) || (proposes(&f.source) && long) {
                    let text = block::block_text(&value);
                    if room.take(&text.text) {
                        hidden |= text.hidden;
                        block_field(f.label.clone(), text, None)
                    } else {
                        too_long = true;
                        if f.whole {
                            unshown.get_or_insert_with(|| Unshown::TooLong(f.label.clone()));
                        }
                        SummaryField::line(f.label.clone(), TOO_LONG)
                    }
                } else {
                    SummaryField::line(f.label.clone(), value)
                },
            );
        }
    }
    // (FIX-331 review) A body that none of the entry's `whole` body values can be read from
    // (not JSON for a JSON value, not sent as a form for a form one) may still carry one the
    // receiver reads: nobody is asked about it. A body one of them reads and that has no such
    // value has none.
    if !inp.body_prefix.is_empty()
        && !whole_body_understood(a, inp)
        && let Some(f) = a
            .fields
            .iter()
            .find(|f| f.whole && on_card(f, inp) && matches!(f.source, Source::Body { .. }))
    {
        unshown.get_or_insert_with(|| Unshown::Unread(f.label.clone()));
    }
    if hidden {
        fields.insert(
            0,
            crate::warning(
                "Some text below has characters that cannot be seen, written out as \\u{…}. Read \
                 it carefully before you approve."
                    .to_owned(),
            ),
        );
    }
    // First on the card, as the other warnings are: what is not verified is not to be missed,
    // and a value is never replaced by the id the request carried.
    const TOO_LARGE: &str = "A text is too long to show on this card, so none of it is shown \
                             (\"not verified: too large\"): read it in the app before you approve.";
    if unverified {
        let mut say = "Some values on this card could not be checked against the app. The ones \
                       marked \"not verified\" are not confirmed: do not rely on what the agent \
                       says they are."
            .to_owned();
        if too_long {
            say = "Some values on this card are not verified: they could not be checked against \
                   the app, or are too long to show. Do not rely on what the agent says they are."
                .to_owned();
        }
        fields.insert(0, crate::warning(say));
    } else if too_long {
        fields.insert(0, crate::warning(TOO_LARGE.to_owned()));
    }
    // (FIX-342) What the change touches that runs CI or says who reviews: before everything.
    let room_left = (aurora_core::limits::SUMMARY_FIELDS_MAX as usize).saturating_sub(fields.len());
    if let Some(w) = &a.file_warnings {
        fields.splice(0..0, file_warning_rows(w, inp, room_left));
    }
    // (FIX-331 review) A card keeps its first `SUMMARY_FIELDS_MAX` rows: a `whole` value past
    // them would be dropped unseen.
    if let Some(f) = fields
        .iter()
        .skip(aurora_core::limits::SUMMARY_FIELDS_MAX as usize)
        .find(|r| a.fields.iter().any(|f| f.whole && f.label == r.label))
    {
        unshown.get_or_insert_with(|| Unshown::TooLong(f.label.clone()));
    }
    let link = a
        .link
        .as_ref()
        .and_then(|t| render_link(t.parts(), inp, &fields));
    let summary = ApprovalSummary {
        title: a.title.clone(),
        fields,
        text: None,
        link,
        group: None,
        source: SummarySource::Template,
        raw: false,
    }
    .clamp();
    (summary, unshown)
}

/// (FIX-342) The files the request names, where the entry says to look, each normalised. A
/// body that cannot be read names none: the card says so, or the request is refused, through
/// its fields.
fn named_files(w: &FileWarnings, inp: &Input<'_>) -> Vec<String> {
    let decoded = |segment: &str| percent_decode_str(segment).decode_utf8_lossy().into_owned();
    let mut out: Vec<String> = Vec::new();
    for at in &w.files {
        let found: Vec<String> = match at {
            FilePath::Json(pointer) if !inp.truncated => json_at(inp.body_prefix, pointer, true)
                .unwrap_or_default()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            FilePath::Json(_) => Vec::new(),
            FilePath::Segment(n) => path_segment(inp.raw_path, *n as usize)
                .map(decoded)
                .into_iter()
                .collect(),
            FilePath::SegmentsFrom(n) => {
                let rest: Vec<String> = inp
                    .raw_path
                    .split('/')
                    .skip(*n as usize)
                    .map(decoded)
                    .collect();
                vec![rest.join("/")]
            }
            FilePath::LookedUp { lookup, take } => match inp.lookups.get(lookup) {
                Some(LookupResult::Verified(values)) => {
                    values.get(take).cloned().into_iter().collect()
                }
                Some(LookupResult::Each(items)) => items
                    .iter()
                    .filter_map(|i| i.result.as_ref().ok()?.get(take).cloned())
                    .collect(),
                Some(LookupResult::NotVerified(_)) | None => Vec::new(),
            },
        };
        out.extend(found.iter().map(|f| normalized_file_path(f)));
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|f| !f.is_empty() && seen.insert(f.clone()));
    out
}

/// (FIX-342) The warnings for the marked files the request names: one row per file while the
/// card has `room` rows left for them, else one per kind with the number of files. Never so
/// many that a row of the card is pushed off it.
fn file_warning_rows(w: &FileWarnings, inp: &Input<'_>, room: usize) -> Vec<SummaryField> {
    let files = named_files(w, inp);
    let kinds: Vec<(&str, Vec<&String>)> = w
        .marked
        .iter()
        .map(|m| {
            (
                m.say.as_str(),
                files.iter().filter(|f| m.matches(f)).collect(),
            )
        })
        .filter(|(_, found): &(&str, Vec<&String>)| !found.is_empty())
        .collect();
    let each = kinds.iter().map(|(_, found)| found.len()).sum::<usize>() <= room;
    let mut rows = Vec::new();
    for (say, found) in kinds {
        if each || found.len() == 1 {
            rows.extend(
                found
                    .iter()
                    .map(|f| crate::warning(format!("{say} File: {}", written_out(f)))),
            );
        } else if let Some(first) = found.first() {
            rows.push(crate::warning(format!(
                "{say} {} files, the first is {}",
                found.len(),
                written_out(first)
            )));
        }
    }
    rows
}

/// A name in quotes with every character nobody would see written out.
fn written_out(name: &str) -> String {
    quote(name)
        .chars()
        .map(|c| {
            if unseen(c) {
                format!("\\u{{{:X}}}", u32::from(c))
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// (FIX-338) What a card does with the JSON member a `whole` field reads.
enum Member {
    /// The decoded value (or nothing, when the body does not carry the member) is right.
    AsRead,
    /// It is there and empty: the card says so.
    Empty(&'static str),
    /// It is there and the card cannot show all of it.
    Unread,
    /// It is a list with more entries than a card lists.
    TooLong,
    /// (P6-GL2-2) An object or list: shown as compact JSON.
    Compact(String),
}

/// For a field that reads one JSON pointer (a final `*` lists an array), a variable list, a
/// commit's actions or a file content: a member of the body that the decoded value does not
/// stand for in full. `null` counts as absent, as before; a body that does not parse is judged
/// elsewhere.
fn member_shown(source: &Source, inp: &Input<'_>) -> Member {
    let Source::Body { steps } = source else {
        return Member::AsRead;
    };
    // `decoded`: the list is read by a decoder of its own, which says whether it is all shown.
    let (pointer, list, decoded) = match steps.as_slice() {
        [Decoder::Json(p)] => match p.strip_suffix("/*") {
            Some(base) => (base, true, false),
            None => (p.as_str(), false, false),
        },
        [
            Decoder::Variables(p)
            | Decoder::CommitActions(p)
            | Decoder::LfsObjects(p)
            | Decoder::Names(p),
        ] => (p.as_str(), true, true),
        [Decoder::ContentSize(c)] => (c.content.as_str(), false, true),
        [Decoder::Inputs(p)] => (p.as_str(), false, true),
        [Decoder::Members(m)] => (m.at.as_str(), false, true),
        _ => return Member::AsRead,
    };
    let named = matches!(steps.as_slice(), [Decoder::Inputs(_)]);
    // (FIX-374) The members of an object, but the ones another row shows.
    let except = match steps.as_slice() {
        [Decoder::Members(m)] => Some(m.except.as_slice()),
        _ => None,
    };
    let max_entries = matches!(steps.as_slice(), [Decoder::CommitActions(_)])
        .then_some(aurora_core::limits::CARD_COMMIT_ACTIONS_MAX as usize);
    if inp.truncated || pointer.contains('*') {
        return Member::AsRead;
    }
    let Some(doc) = json::parse(inp.body_prefix) else {
        return Member::AsRead;
    };
    // (FIX-372) The empty pointer is the whole body: shown as compact JSON whatever its kind
    // (`null` is `null`, the string "42" is not the number 42), so nothing a request stores
    // looks like something else or is left off.
    if pointer.is_empty() && !list && !decoded {
        return if repeats_a_name(&doc) {
            Member::Unread
        } else {
            Member::Compact(compact(&doc))
        };
    }
    let node = match doc.lookup(pointer) {
        Lookup::Found(Node::Scalar(serde_json::Value::Null)) | Lookup::Missing => {
            return Member::AsRead;
        }
        Lookup::Found(n) => n,
        Lookup::Ambiguous => return Member::Unread,
    };
    match node {
        Node::Object(members) if named => {
            if members.is_empty() {
                Member::Empty("(none)")
            } else if members.len() > aurora_core::limits::CARD_INPUTS_MAX as usize {
                Member::TooLong
            } else if members
                .iter()
                .enumerate()
                .all(|(i, (name, _))| members[..i].iter().all(|(other, _)| other != name))
                && source_value(source, inp).is_some()
            {
                Member::AsRead
            } else {
                Member::Unread
            }
        }
        // (FIX-374) A name repeated at any depth (the excepted ones too) has two readings. An
        // object with nothing left shows nothing; one with members left must give lines.
        Node::Object(members) if except.is_some() => {
            let except = except.unwrap_or_default();
            if repeats_a_name(node) {
                Member::Unread
            } else if members.iter().all(|(n, v)| {
                let cleared = matches!(v, Node::Scalar(serde_json::Value::Null))
                    || matches!(v, Node::Scalar(serde_json::Value::String(s)) if s.is_empty());
                except.contains(n) && !cleared
            }) || source_value(source, inp).is_some()
            {
                Member::AsRead
            } else {
                Member::Unread
            }
        }
        // Anything but an object (`null` and absent were answered above) is not read.
        _ if named || except.is_some() => Member::Unread,
        // A content's size is shown, an empty one included, or the content cannot be measured.
        Node::Scalar(_) if decoded && !list => match source_value(source, inp) {
            Some(_) => Member::AsRead,
            None => Member::Unread,
        },
        Node::Array(items) if list => {
            if items.is_empty() {
                Member::Empty("(empty list)")
            } else if max_entries.is_some_and(|max| items.len() > max) {
                Member::TooLong
            } else if decoded {
                match source_value(source, inp) {
                    Some(_) => Member::AsRead,
                    None => Member::Unread,
                }
            } else if !items
                .iter()
                .all(|n| matches!(n, Node::Scalar(v) if scalar_text(v).is_some()))
            {
                Member::Unread
            } else if source_value(source, inp).is_none_or(|v| v.is_empty()) {
                Member::Empty("\"\" (empty)")
            } else {
                Member::AsRead
            }
        }
        Node::Scalar(serde_json::Value::String(s)) if !list && s.is_empty() => {
            Member::Empty("\"\" (empty)")
        }
        Node::Scalar(_) if !list => Member::AsRead,
        // (P6-GL2-2) A `whole` member that is an object or a list is shown as compact JSON,
        // members in the order received; a name repeated at any depth has two readings.
        Node::Object(_) | Node::Array(_) if !list && !decoded => {
            if repeats_a_name(node) {
                Member::Unread
            } else {
                Member::Compact(compact(node))
            }
        }
        _ => Member::Unread,
    }
}

/// Whether an object anywhere in `node` names a member twice.
fn repeats_a_name(node: &Node) -> bool {
    match node {
        Node::Scalar(_) => false,
        Node::Array(items) => items.iter().any(repeats_a_name),
        Node::Object(members) => members
            .iter()
            .enumerate()
            .any(|(i, (n, v))| members[..i].iter().any(|(o, _)| o == n) || repeats_a_name(v)),
    }
}

/// (P6-GL2-2) `node` as compact JSON: members in the order received, strings escaped, no space
/// added.
fn compact(node: &Node) -> String {
    match node {
        Node::Scalar(v) => v.to_string(),
        Node::Array(items) => format!(
            "[{}]",
            items.iter().map(compact).collect::<Vec<_>>().join(",")
        ),
        Node::Object(members) => format!(
            "{{{}}}",
            members
                .iter()
                .map(|(k, v)| format!("{}:{}", serde_json::Value::String(k.clone()), compact(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

/// (FIX-338) The lines of a variable list; `None` unless every entry is an object of a
/// string `key` and a string `value`, with at most a `variable_type` of `env_var` or `file`.
/// No value is cut: one that does not fit the card refuses the request.
fn variable_lines(list: &serde_json::Value) -> Option<String> {
    let lines: Vec<String> = list
        .as_array()?
        .iter()
        .map(|entry| {
            let o = entry.as_object()?;
            if o.keys()
                .any(|k| !matches!(k.as_str(), "key" | "value" | "variable_type"))
            {
                return None;
            }
            let key = o.get("key")?.as_str()?;
            let value = o.get("value")?.as_str()?;
            let kind = match o.get("variable_type") {
                None => "",
                Some(v) => match v.as_str()? {
                    "env_var" => "",
                    "file" => " (file)",
                    _ => return None,
                },
            };
            Some(format!("{} = {}{kind}", quote(key), quote(value)))
        })
        .collect::<Option<_>>()?;
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A text in quotes, on one line, that cannot close its quotes or start another line.
fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// (FIX-341) What a card says of a file content instead of showing it: its lines and bytes,
/// decoded when sent as base64 (line breaks and white space in the base64 aside). `None` for
/// another encoding or base64 that does not decode: its size is not known.
fn content_size(content: &str, encoding: Option<&str>) -> Option<String> {
    let (bytes, sent) = match encoding {
        None | Some("text") => (content.as_bytes().to_vec(), ""),
        Some("base64") => {
            let packed: String = content
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .collect();
            (STANDARD.decode(packed).ok()?, ", sent as base64")
        }
        Some(_) => return None,
    };
    let breaks = bytes.iter().filter(|b| **b == b'\n').count();
    let lines = breaks + usize::from(bytes.last().is_some_and(|b| *b != b'\n'));
    let count = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    Some(format!(
        "{}, {}{sent}",
        count(lines, "line"),
        count(bytes.len(), "byte")
    ))
}

/// (FIX-341) The lines of a commit's actions: what happens to which file, with the size of the
/// new content and never the content. `None` unless every entry is an object of only the
/// members a line says, each of its kind (`null` counts as absent), and the list is no longer
/// than a card lists.
fn commit_lines(list: &serde_json::Value) -> Option<String> {
    let list = list.as_array()?;
    if list.len() > aurora_core::limits::CARD_COMMIT_ACTIONS_MAX as usize {
        return None;
    }
    let lines: Vec<String> = list.iter().map(commit_line).collect::<Option<_>>()?;
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A list of names, each quoted; `None` unless it holds only strings and at least one.
fn quoted_names(list: &serde_json::Value) -> Option<String> {
    let names: Vec<String> = list
        .as_array()?
        .iter()
        .map(|n| n.as_str().map(quote))
        .collect::<Option<_>>()?;
    (!names.is_empty()).then(|| names.join(", "))
}

/// The lines of a workflow's named inputs, in the order sent; `None` unless the object holds
/// only strings, numbers and booleans, and no more of them than a card lists.
fn input_lines(inputs: &serde_json::Value) -> Option<String> {
    let inputs = inputs.as_object()?;
    if inputs.len() > aurora_core::limits::CARD_INPUTS_MAX as usize {
        return None;
    }
    let lines: Vec<String> = inputs
        .iter()
        .map(|(name, value)| {
            let value = match value {
                serde_json::Value::String(s) => quote(s),
                serde_json::Value::Bool(_) | serde_json::Value::Number(_) => value.to_string(),
                _ => return None,
            };
            Some(format!("{} = {value}", quote(name)))
        })
        .collect::<Option<_>>()?;
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// (FIX-374) The lines of an object's members, in the order sent, but the ones named in
/// `except`: the name quoted as `variables` quotes (so no name passes for another line), then
/// ` = ` and the value as compact JSON (a string is quoted, so `"1"` is not `1`). Names match
/// exactly, so a spelling that differs is shown. `None` for something that is no object and for
/// an object with no member left. No value is cut: one that does not fit the card refuses the
/// request.
fn member_lines(object: &serde_json::Value, except: &[String]) -> Option<String> {
    let lines: Vec<String> = object
        .as_object()?
        .iter()
        .filter(|(name, value)| member_kept(name, value, except))
        .map(|(name, value)| format!("{} = {value}", quote(name)))
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Whether a member is on the Other fields lines: one not named in `except`, and one that is
/// named but is `null` or an empty string, which no row shows (a row of its own says nothing for
/// either, yet the request clears the field with it).
fn member_kept(name: &str, value: &serde_json::Value, except: &[String]) -> bool {
    !except.iter().any(|e| e == name)
        || matches!(value, serde_json::Value::Null)
        || matches!(value, serde_json::Value::String(s) if s.is_empty())
}

/// A path segment a server cannot read as another number than it says: plain digits (`0`, or
/// digits with no leading zero), or a name that starts with a letter, `_` or `.`.
fn reads_as_written(segment: &str) -> bool {
    let number = segment == "0"
        || (!segment.is_empty()
            && !segment.starts_with('0')
            && segment.bytes().all(|b| b.is_ascii_digit()));
    number
        || segment
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'.'))
}

/// (FIX-343) How many Git LFS objects a list holds and their total size; `None` unless every
/// entry is an object with a text `oid` and a whole `size` of 0 or more, and the total is one.
fn lfs_objects(list: &serde_json::Value) -> Option<String> {
    let list = list.as_array()?;
    let total = list.iter().try_fold(0u64, |sum, entry| {
        entry.get("oid")?.as_str()?;
        sum.checked_add(entry.get("size")?.as_u64()?)
    })?;
    let count = |n: u64, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    (!list.is_empty()).then(|| {
        format!(
            "{}, {} in total",
            count(list.len() as u64, "object"),
            count(total, "byte")
        )
    })
}

fn commit_line(entry: &serde_json::Value) -> Option<String> {
    const MEMBERS: [&str; 7] = [
        "action",
        "file_path",
        "previous_path",
        "content",
        "encoding",
        "last_commit_id",
        "execute_filemode",
    ];
    let o = entry.as_object()?;
    if o.keys().any(|k| !MEMBERS.contains(&k.as_str())) {
        return None;
    }
    let text = |name: &str| match o.get(name) {
        None | Some(serde_json::Value::Null) => Some(None),
        Some(v) => v.as_str().map(Some),
    };
    let action = text("action")??;
    if !matches!(action, "create" | "update" | "move" | "delete" | "chmod") {
        return None;
    }
    let mut line = format!("{action} {}", quote(text("file_path")??));
    if let Some(from) = text("previous_path")? {
        line.push_str(&format!(" from {}", quote(from)));
    }
    let encoding = text("encoding")?;
    if !matches!(encoding, None | Some("text" | "base64")) {
        return None;
    }
    let mut parts = Vec::new();
    match text("content")? {
        Some(content) => parts.push(content_size(content, encoding)?),
        // The server refuses an update that names no `content`: no card says what it would do.
        None if action == "update" && !o.contains_key("content") => return None,
        // A moved file keeps its content; a file created without one, or created or updated
        // with `null`, is empty.
        None if action == "move" => parts.push("content unchanged".to_owned()),
        None if matches!(action, "create" | "update") => {
            parts.push("empty file (no content sent)".to_owned());
        }
        None => {}
    }
    match o.get("execute_filemode") {
        None | Some(serde_json::Value::Null) => {}
        Some(v) => parts.push(format!(
            "executable bit {}",
            if v.as_bool()? { "on" } else { "off" }
        )),
    }
    if let Some(id) = text("last_commit_id")? {
        parts.push(format!("only if its last commit is {}", quote(id)));
    }
    if !parts.is_empty() {
        line.push_str(": ");
        line.push_str(&parts.join(", "));
    }
    Some(line)
}

/// (P6-CARD-4) A row that shows a text whole over several lines.
fn block_field(label: String, text: BlockText, heading: Option<String>) -> SummaryField {
    SummaryField {
        label,
        block: Some(TextBlock {
            lines: text.lines,
            heading,
            note: text.note,
        }),
        value: text.text,
    }
}

/// (P6-CARD-4) A source that gives the text a request proposes to write (a code suggestion in
/// a comment).
fn proposes(s: &Source) -> bool {
    matches!(s, Source::Body { steps }
        if steps.iter().any(|d| matches!(d, Decoder::Suggestion(_))))
}

/// Why no value from the body may be used: it has more than one reading.
fn body_doubt(a: &Approval, inp: &Input<'_>) -> Option<&'static str> {
    let reads_body = sources(a, inp).any(|s| matches!(s, Source::Body { .. }));
    if inp.truncated || !reads_body {
        None
    } else if sources(a, inp)
        .any(|s| matches!(s, Source::Body { steps } if has_two_readings(steps, inp.body_prefix)))
    {
        Some("a name appears twice, or also in another case")
    } else if !inp.body_prefix.is_empty() && is_multipart(inp) {
        // (SEC-186) The parts are read by the receiver, not by these decoders.
        Some("it is sent as multipart parts")
    } else if shadowed_by_form(a, inp) {
        Some("it is not sent as JSON and also reads as a form naming a value shown here")
    } else {
        None
    }
}

/// Something a JSON decoder reads has more than one reading.
struct TwoReadings;

/// The nodes `pointer` names in `doc`; with `wildcard`, a `*` segment visits every element of
/// an array (or member of an object).
fn nodes_at<'a>(
    doc: &'a Node,
    pointer: &str,
    wildcard: bool,
) -> Result<Vec<&'a Node>, TwoReadings> {
    let found = |node: &'a Node, pointer: &str| match node.lookup(pointer) {
        Lookup::Found(n) => Ok(Some(n)),
        Lookup::Missing => Ok(None),
        Lookup::Ambiguous => Err(TwoReadings),
    };
    let mut nodes = Vec::new();
    if wildcard && pointer.split('/').any(|s| s == "*") {
        nodes.push(doc);
        for seg in pointer.split('/').skip(1) {
            let mut next = Vec::new();
            for n in nodes {
                match n {
                    Node::Array(a) if seg == "*" => next.extend(a.iter()),
                    Node::Object(o) if seg == "*" => {
                        let mut names = std::collections::HashSet::new();
                        for (k, v) in o {
                            if !names.insert(k) {
                                return Err(TwoReadings);
                            }
                            next.push(v);
                        }
                    }
                    _ if seg == "*" => {}
                    _ => next.extend(found(n, &format!("/{seg}"))?),
                }
            }
            nodes = next;
        }
    } else {
        nodes.extend(found(doc, pointer)?);
    }
    if nodes.iter().any(|n| n.value().is_err()) {
        return Err(TwoReadings);
    }
    Ok(nodes)
}

/// The values at `pointer` in `body`; `None` when it is not JSON or has two readings there.
fn json_at(body: &[u8], pointer: &str, wildcard: bool) -> Option<Vec<serde_json::Value>> {
    let doc = json::parse(body)?;
    let nodes = nodes_at(&doc, pointer, wildcard).ok()?;
    nodes.iter().map(|n| n.value().ok()).collect()
}

/// Why a field that reads JSON or GraphQL from the body cannot, when there is a body: such a
/// field never just vanishes from the card, whatever decoders come before. A value that is only
/// not there is no reason.
fn unreadable_body(a: &Approval, inp: &Input<'_>) -> Option<&'static str> {
    if inp.body_prefix.is_empty() {
        return None;
    }
    sources(a, inp).find_map(|s| {
        let Source::Body { steps } = s else {
            return None;
        };
        let last = steps.iter().rposition(reads_document)?;
        if inp.truncated {
            return Some("The body is longer than what was read");
        }
        unreadable_by(&steps[..=last], inp.body_prefix)
    })
}

fn reads_document(d: &Decoder) -> bool {
    matches!(
        d,
        Decoder::Json(_)
            | Decoder::JsonCount(_)
            | Decoder::JsonText(_)
            | Decoder::Graphql(_)
            | Decoder::Suggestion(_)
            | Decoder::Variables(_)
            | Decoder::CommitActions(_)
            | Decoder::ContentSize(_)
            | Decoder::LfsObjects(_)
            | Decoder::Names(_)
            | Decoder::Inputs(_)
            | Decoder::Members(_)
    )
}

/// Where the chain `steps`, which ends in a JSON or GraphQL step, fails to read `body`.
fn unreadable_by(steps: &[Decoder], body: &[u8]) -> Option<&'static str> {
    let mut v = Val::Bytes(body.to_vec());
    for (i, s) in steps.iter().enumerate() {
        let readable = match s {
            Decoder::Graphql(_) => graphql_request(v.bytes())
                .is_some_and(|(q, _)| graphql_parser::parse_query::<String>(&q).is_ok()),
            _ if reads_document(s) => json::parse(v.bytes()).is_some(),
            _ => true,
        };
        if !readable {
            return Some(match s {
                _ if i > 0 => "Part of the body could not be read",
                Decoder::Graphql(_) => "The body could not be read as a GraphQL request",
                _ => "The body is not valid JSON",
            });
        }
        match step(s, &v) {
            Some(next) => v = next,
            // The document was read and the value is not in it.
            None if reads_document(s) => return None,
            None => return Some("Part of the body could not be read"),
        }
    }
    None
}

/// Whether the body, as the first step of `steps` reads it, has two readings. A body that is
/// not JSON has none.
fn has_two_readings(steps: &[Decoder], body: &[u8]) -> bool {
    let (pointers, wildcard): (Vec<&str>, bool) = match steps.first() {
        Some(Decoder::Json(p)) => (vec![p], true),
        Some(
            Decoder::JsonCount(p)
            | Decoder::JsonText(p)
            | Decoder::Variables(p)
            | Decoder::CommitActions(p)
            | Decoder::LfsObjects(p)
            | Decoder::Names(p)
            | Decoder::Inputs(p),
        ) => (vec![p], false),
        Some(Decoder::Members(m)) => (vec![&m.at], false),
        Some(Decoder::ContentSize(c)) => (vec![&c.content, &c.encoding], false),
        Some(Decoder::Graphql(_)) => (vec!["/query", "/operationName"], false),
        Some(Decoder::Suggestion(s)) => (
            std::iter::once(s.text.as_str())
                .chain(s.line.as_deref())
                .collect(),
            false,
        ),
        _ => return false,
    };
    json::parse(body).is_some_and(|doc| {
        pointers
            .iter()
            .any(|p| nodes_at(&doc, p, wildcard).is_err())
    })
}

fn path_segment(path: &str, n: usize) -> Option<&str> {
    // 1-based over the `/`-split path (index 0 is the empty part before the leading `/`).
    path.split('/').nth(n).filter(|s| !s.is_empty())
}

/// (FIX-342) The path from segment `n` (counted as [`path_segment`] does) to its end,
/// percent-decoded; as sent where the decoding is not text. What the decoding brings that nobody
/// would see, a line break or a turn of the writing direction among it, is written out.
fn path_from(path: &str, n: usize) -> String {
    let rest: Vec<&str> = path.split('/').skip(n).collect();
    let rest = rest.join("/");
    match percent_decode_str(&rest).decode_utf8() {
        Ok(decoded) => visible(&decoded),
        Err(_) => rest,
    }
}

/// The text with every character nobody would see, and every control character, written out.
fn visible(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || unseen(c) {
                format!("\\u{{{:X}}}", u32::from(c))
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// What an urlencoded document (a query, a form body) says of one name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reading {
    Missing,
    One(String),
    /// Receivers may read it differently: given twice (some read the first, Rack the last),
    /// in another spelling a receiver folds into the name (`Body`, `[body]`, ` body`: Rack reads
    /// the last two as `body`), or split differently by receivers that also split on `;`.
    Doubt,
}

/// A name as receivers may fold it: without case, white space or brackets.
fn folded(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '[' | ']'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn pairs_reading(raw: &str, name: &str, also_semicolon: bool) -> Reading {
    let want = folded(name);
    let mut found = None;
    let mut times = 0_usize;
    for pair in raw
        .split(|c| c == '&' || (also_semicolon && c == ';'))
        .filter(|p| !p.is_empty())
    {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let k = form_decode(k);
        if k == name {
            times += 1;
            found = Some(form_decode(v));
        } else if folded(&k) == want {
            return Reading::Doubt;
        }
    }
    match (times, found) {
        (0, _) => Reading::Missing,
        (1, Some(v)) => Reading::One(v),
        _ => Reading::Doubt,
    }
}

/// (SEC-186) `name` in an urlencoded document, read as every receiver would or not at all.
fn urlencoded(raw: &str, name: &str) -> Reading {
    let plain = pairs_reading(raw, name, false);
    if plain == pairs_reading(raw, name, true) {
        plain
    } else {
        Reading::Doubt
    }
}

fn query_param(query: Option<&str>, name: &str) -> Option<String> {
    match urlencoded(query?, name) {
        Reading::One(v) => Some(v),
        Reading::Missing | Reading::Doubt => None,
    }
}

fn form_decode(s: &str) -> String {
    let s = s.replace('+', " ");
    percent_decode_str(&s).decode_utf8_lossy().into_owned()
}

/// The request's media type, lower case, without parameters; `None` without a content type.
fn media_type(inp: &Input<'_>) -> Option<(String, String)> {
    let ct = (inp.header)("content-type")?;
    let lower = ct.to_ascii_lowercase();
    let media = lower
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    Some((media, lower))
}

/// A receiver reads the body as a form: its content type says so, or there is none (Rack reads
/// a body without one as a form).
fn read_as_form(inp: &Input<'_>) -> bool {
    media_type(inp).is_none_or(|(m, _)| m == "application/x-www-form-urlencoded")
}

fn is_multipart(inp: &Input<'_>) -> bool {
    media_type(inp).is_some_and(|(m, all)| m.starts_with("multipart/") || all.contains("boundary"))
}

fn says_json(inp: &Input<'_>) -> bool {
    media_type(inp).is_some_and(|(m, _)| m == "application/json" || m.ends_with("+json"))
}

/// The top-level member a JSON or GraphQL field reads (`/position/new_line` → `position`).
fn members_read(steps: &[Decoder]) -> Vec<String> {
    let first = |p: &str| {
        p.split('/')
            .nth(1)
            .map(|s| s.replace("~1", "/").replace("~0", "~"))
    };
    match steps.first() {
        Some(
            Decoder::Json(p)
            | Decoder::JsonCount(p)
            | Decoder::JsonText(p)
            | Decoder::Variables(p)
            | Decoder::CommitActions(p)
            | Decoder::LfsObjects(p)
            | Decoder::Names(p)
            | Decoder::Inputs(p),
        ) => first(p).into_iter().collect(),
        Some(Decoder::Members(m)) => first(&m.at).into_iter().collect(),
        Some(Decoder::ContentSize(c)) => [&c.content, &c.encoding]
            .into_iter()
            .filter_map(|p| first(p))
            .collect(),
        Some(Decoder::Graphql(_)) => vec!["query".to_owned(), "operationName".to_owned()],
        Some(Decoder::Suggestion(s)) => std::iter::once(s.text.as_str())
            .chain(s.line.as_deref())
            .filter_map(first)
            .collect(),
        _ => Vec::new(),
    }
}

/// (SEC-186) A JSON body whose content type does not say JSON is read as a form by some
/// receivers (a Rack application reads `{"title":"A","x":"&title=B&"}` sent as a form, or with
/// no content type, as the title "B"). It has a second reading when, read as a form, it names a member
/// a JSON field of the card reads, in any spelling (`title`, `[title]`, `title[x]`,
/// `position[…]`).
fn shadowed_by_form(a: &Approval, inp: &Input<'_>) -> bool {
    // A body that is not JSON shows no JSON value: one reading.
    if inp.body_prefix.is_empty() || says_json(inp) || json::parse(inp.body_prefix).is_none() {
        return false;
    }
    let Ok(text) = std::str::from_utf8(inp.body_prefix) else {
        return false;
    };
    let members: Vec<String> = sources(a, inp)
        .filter_map(|s| match s {
            Source::Body { steps } => Some(members_read(steps)),
            _ => None,
        })
        .flatten()
        .map(|m| folded(&m))
        .filter(|m| !m.is_empty())
        .collect();
    !members.is_empty()
        && text
            .split(['&', ';'])
            .filter_map(|pair| pair.split_once('=').map(|(k, _)| folded(&form_decode(k))))
            .any(|k| members.iter().any(|m| k.starts_with(m.as_str())))
}

/// Why the values a card reads from the address or a form must not be shown: `(query, form)`.
fn params_in_doubt(a: &Approval, inp: &Input<'_>) -> (bool, bool) {
    let mut query = false;
    let mut form = false;
    let body = std::str::from_utf8(inp.body_prefix).ok();
    for s in sources(a, inp) {
        match s {
            Source::Query { name } => {
                query |= inp
                    .query
                    .is_some_and(|q| urlencoded(q, name) == Reading::Doubt);
            }
            Source::Body { steps } if !inp.truncated && read_as_form(inp) => {
                if let Some(Decoder::Form(name)) = steps.first() {
                    form |= body.is_some_and(|b| urlencoded(b, name) == Reading::Doubt);
                }
            }
            _ => {}
        }
    }
    (query, form)
}

fn form_first(steps: &[Decoder]) -> bool {
    matches!(steps.first(), Some(Decoder::Form(_)))
}

/// Headers that are never shown, whatever a template says.
#[must_use]
pub fn header_forbidden(name: &str, injected: &[String]) -> bool {
    let n = name.to_ascii_lowercase();
    n == "authorization"
        || n == "cookie"
        || n == "x-api-key"
        || n.starts_with("proxy-")
        || n.starts_with("x-aurora-")
        || injected.contains(&n)
}

fn source_value(s: &Source, inp: &Input<'_>) -> Option<String> {
    match s {
        Source::Path { segment } => path_segment(inp.path, *segment as usize).map(str::to_owned),
        Source::PathFrom { segment } => Some(path_from(inp.raw_path, *segment as usize)),
        Source::Query { name } => query_param(inp.query, name),
        Source::Header { name } => {
            if header_forbidden(name, inp.injected_headers) {
                return None;
            }
            (inp.header)(name)
        }
        Source::Method { say } => Some(
            say.get(inp.method)
                .cloned()
                .unwrap_or_else(|| inp.method.to_owned()),
        ),
        Source::Body { steps } => {
            // A form value is what a receiver reads only when it reads the body as a form.
            if inp.truncated || (form_first(steps) && !read_as_form(inp)) {
                return None;
            }
            run_steps(steps, inp.body_prefix)
        }
        // Read from the lookups' results by `summarize`; never a value of the request.
        Source::Lookup { .. } => None,
        // The repository and object names are no secrets, however long: the approver reads
        // them as they are sent.
        Source::Repository => repository(inp.raw_path),
        // Built by `summarize` from the update list the gateway read.
        Source::PushUpdates => None,
        Source::TailSegment {
            tail,
            name_or_number,
        } => tail_match(tail, inp.raw_path)
            .flatten()
            .filter(|s| !name_or_number || reads_as_written(s))
            .map(str::to_owned),
        Source::Words { text } => Some(text.clone()),
    }
}

enum Val {
    Bytes(Vec<u8>),
    Text(String),
}

impl Val {
    fn bytes(&self) -> &[u8] {
        match self {
            Val::Bytes(b) => b,
            Val::Text(t) => t.as_bytes(),
        }
    }
    fn text(&self) -> Option<&str> {
        match self {
            Val::Bytes(b) => std::str::from_utf8(b).ok(),
            Val::Text(t) => Some(t),
        }
    }
}

/// Runs the decoder chain over the body; the last step must yield text.
pub fn run_steps(steps: &[Decoder], body: &[u8]) -> Option<String> {
    let mut v = Val::Bytes(body.to_vec());
    for s in steps {
        v = step(s, &v)?;
    }
    match v {
        Val::Text(t) => Some(t),
        Val::Bytes(b) => String::from_utf8(b).ok(),
    }
}

fn step(d: &Decoder, v: &Val) -> Option<Val> {
    match d {
        Decoder::Json(ptr) if ptr.split('/').any(|s| s == "*") => {
            // (FIX-118) `*` visits every element of an array (or member of an object); the scalar
            // leaves are listed, comma-separated, so every recipient or attendee is shown.
            let nodes = json_at(v.bytes(), ptr, true)?;
            let leaves: Vec<String> = nodes.iter().filter_map(scalar_text).collect();
            (!leaves.is_empty()).then(|| Val::Text(leaves.join(", ")))
        }
        Decoder::Json(ptr) => scalar_text(json_at(v.bytes(), ptr, false)?.first()?).map(Val::Text),
        Decoder::Form(name) => match urlencoded(v.text()?, name) {
            Reading::One(val) => Some(Val::Text(val)),
            Reading::Missing | Reading::Doubt => None,
        },
        Decoder::Graphql(sel) => graphql(v.bytes(), *sel).map(Val::Text),
        Decoder::Base64url(_) => {
            let t = v.text()?.trim().trim_end_matches('=');
            URL_SAFE_NO_PAD.decode(t).ok().map(Val::Bytes)
        }
        Decoder::Base64(_) => {
            let t = v.text()?.trim().trim_end_matches('=');
            STANDARD_NO_PAD.decode(t).ok().map(Val::Bytes)
        }
        Decoder::MimeHeader(name) => {
            let msg = MessageParser::default().parse(v.bytes())?;
            // (FIX-118) Every header of that name: a second `To:` or `Cc:` line is a recipient
            // too, and an approval must show who gets the mail.
            let mut parts = Vec::new();
            for h in msg.headers().all(name.as_str()) {
                let s = match h.value() {
                    HeaderValue::Text(t) => t.to_owned(),
                    HeaderValue::Address(list) => list
                        .mailboxes()
                        .map(|m| match (m.name(), m.address()) {
                            (Some(n), Some(a)) => format!("{n} <{a}>"),
                            (None, Some(a)) => a.to_owned(),
                            (Some(n), None) => n.to_owned(),
                            // The parser keeps the place of an address it refuses (a control
                            // character in it): the card says that somebody is there.
                            (None, None) => UNREADABLE_RECIPIENT.to_owned(),
                        })
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(", "),
                    other => other.as_text()?.to_owned(),
                };
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            if parts.is_empty() {
                return None;
            }
            Some(Val::Text(parts.join(", ")))
        }
        Decoder::Ical(prop) => {
            let text = std::str::from_utf8(v.bytes()).ok()?;
            let out = ical_values(text, prop);
            (!out.is_empty()).then(|| Val::Text(out.join(", ")))
        }
        Decoder::MimeAttachments(_) => {
            let msg = MessageParser::default().parse(v.bytes())?;
            Some(Val::Text(msg.attachments().len().to_string()))
        }
        Decoder::JsonCount(ptr) => {
            let n = match json_at(v.bytes(), ptr, false)?.first() {
                Some(serde_json::Value::Array(a)) => a.len(),
                Some(_) => return None,
                None => 0,
            };
            Some(Val::Text(n.to_string()))
        }
        Decoder::JsonText(ptr) => {
            let mut out = Vec::new();
            collect_text(json_at(v.bytes(), ptr, false)?.first()?, &mut out, 0);
            (!out.is_empty()).then(|| Val::Text(out.join(" ")))
        }
        Decoder::Suggestion(src) => suggestion_words(v.bytes(), src).map(Val::Text),
        Decoder::Variables(ptr) => {
            variable_lines(json_at(v.bytes(), ptr, false)?.first()?).map(Val::Text)
        }
        Decoder::LfsObjects(ptr) => {
            lfs_objects(json_at(v.bytes(), ptr, false)?.first()?).map(Val::Text)
        }
        Decoder::Inputs(ptr) => {
            input_lines(json_at(v.bytes(), ptr, false)?.first()?).map(Val::Text)
        }
        Decoder::Members(m) => {
            member_lines(json_at(v.bytes(), &m.at, false)?.first()?, &m.except).map(Val::Text)
        }
        Decoder::Names(ptr) => {
            quoted_names(json_at(v.bytes(), ptr, false)?.first()?).map(Val::Text)
        }
        Decoder::CommitActions(ptr) => {
            commit_lines(json_at(v.bytes(), ptr, false)?.first()?).map(Val::Text)
        }
        Decoder::ContentSize(c) => {
            let content = json_at(v.bytes(), &c.content, false)?;
            let encoding = match json_at(v.bytes(), &c.encoding, false)?.first() {
                None | Some(serde_json::Value::Null) => None,
                Some(e) => Some(e.as_str()?.to_owned()),
            };
            content_size(content.first()?.as_str()?, encoding.as_deref()).map(Val::Text)
        }
        Decoder::MimeText(_) => {
            let msg = MessageParser::default().parse(v.bytes())?;
            let part = msg
                .parts()
                .find(|p| !p.is_multipart() && p.is_content_type("text", "plain"))?;
            let t = part.text_prefix(SUMMARY_TEXT_MAX)?;
            Some(Val::Text(t.into_owned()))
        }
    }
}

/// (FIX-324) What the `suggestion` fences of the comment at `src.text` propose, one sentence
/// each, joined with a line break: the lines (counted from the commented line at `src.line`
/// where there is one), then the proposed text as it will be committed. A comment with fences
/// this reader cannot fully read says so after the sentences; one with none gives no value.
fn suggestion_words(body: &[u8], src: &SuggestionSource) -> Option<String> {
    let text = scalar_text(json_at(body, &src.text, false)?.first()?)?;
    let line: Option<u64> = src.line.as_deref().and_then(|p| {
        let found = json_at(body, p, false)?;
        match found.first()? {
            serde_json::Value::Number(n) => n.as_u64(),
            serde_json::Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }
    });
    let blocks = aurora_core::suggestion::blocks(&text);
    let unread = aurora_core::suggestion::unread(&text);
    if blocks.is_empty() && !unread {
        return None;
    }
    // The notice and the count come first, so they are read before the proposed texts.
    let mut out: Vec<String> = Vec::new();
    if unread {
        out.push(
            "The comment has text the receiver may read as a suggestion that this card could \
             not read; read the comment in full."
                .to_owned(),
        );
    }
    if blocks.len() > 1 {
        out.push(format!("{} suggestions.", blocks.len()));
    }
    out.extend(blocks.iter().map(|b| {
        let lines = match line {
            Some(l) => {
                let first = l.saturating_sub(u64::from(b.above)).max(1);
                let last = l.saturating_add(u64::from(b.below));
                if first == last {
                    format!("line {first}")
                } else {
                    format!("lines {first}-{last}")
                }
            }
            None => match (b.above, b.below) {
                (0, 0) => "the commented line".to_owned(),
                (a, 0) => format!("the commented line and {a} above it"),
                (0, d) => format!("the commented line and {d} below it"),
                (a, d) => format!("the commented line, {a} above it and {d} below it"),
            },
        };
        if b.text.is_empty() {
            format!("Suggests replacing {lines} with: nothing (the lines are deleted)")
        } else {
            format!("Suggests replacing {lines} with:\n{}", b.text)
        }
    }));
    Some(out.join("\n"))
}

fn scalar_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        x @ (serde_json::Value::Number(_) | serde_json::Value::Bool(_)) => Some(x.to_string()),
        _ => None,
    }
}

/// (P5-CALDAV) The values of property `prop` of the `VEVENT`s in an iCalendar body: lines unfolded,
/// text unescaped, each clamped; a date-time carries its `TZID` (or `UTC` for a `Z` time) and an
/// attendee its common name before the address, so an approval shows when and who exactly.
fn ical_values(text: &str, prop: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        match (raw.strip_prefix([' ', '\t']), lines.last_mut()) {
            (Some(more), Some(last)) => last.push_str(more),
            _ => lines.push(raw.to_owned()),
        }
    }
    let want = prop.to_ascii_uppercase();
    let mut in_event = false;
    let mut out = Vec::new();
    for line in &lines {
        let upper = line.to_ascii_uppercase();
        if upper == "BEGIN:VEVENT" {
            in_event = true;
            continue;
        }
        if upper == "END:VEVENT" {
            in_event = false;
            continue;
        }
        if !in_event {
            continue;
        }
        // The first `:` outside a quoted parameter value splits the name and parameters from the value.
        let mut quoted = false;
        let Some(split) = line.char_indices().find_map(|(i, c)| {
            if c == '"' {
                quoted = !quoted;
            }
            (c == ':' && !quoted).then_some(i)
        }) else {
            continue;
        };
        let (head, value) = (&line[..split], &line[split + 1..]);
        let mut parts = head.split(';');
        if !parts.next().is_some_and(|n| n.eq_ignore_ascii_case(&want)) {
            continue;
        }
        let param = |name: &str| {
            parts.clone().find_map(|p| {
                let (k, v) = p.split_once('=')?;
                k.eq_ignore_ascii_case(name)
                    .then(|| v.trim_matches('"').to_owned())
            })
        };
        let value = value
            .replace("\\n", " ")
            .replace("\\N", " ")
            .replace("\\,", ",")
            .replace("\\;", ";")
            .replace("\\\\", "\\");
        let mut shown = match want.as_str() {
            "ATTENDEE" | "ORGANIZER" => {
                let addr = value
                    .strip_prefix("mailto:")
                    .or_else(|| value.strip_prefix("MAILTO:"))
                    .unwrap_or(&value)
                    .to_owned();
                match param("CN") {
                    Some(cn) if !cn.is_empty() => format!("{cn} <{addr}>"),
                    _ => addr,
                }
            }
            "DTSTART" | "DTEND" | "DUE" => match (param("TZID"), value.ends_with('Z')) {
                (Some(tz), _) => format!("{value} ({tz})"),
                (None, true) => format!("{value} (UTC)"),
                (None, false) => value,
            },
            _ => value,
        };
        if shown.chars().count() > 200 {
            shown = shown.chars().take(200).collect::<String>() + "…";
        }
        if !shown.is_empty() {
            out.push(shown);
        }
    }
    out
}

/// Every string stored under a `text` or `content` key below `v` (nested document and rich-text
/// block formats), in document order; a string `v` is its own text.
fn collect_text(v: &serde_json::Value, out: &mut Vec<String>, depth: usize) {
    if depth > 32 {
        return;
    }
    match v {
        serde_json::Value::String(s) if depth == 0 => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| collect_text(x, out, depth + 1)),
        serde_json::Value::Object(o) => {
            for (k, x) in o {
                match x {
                    serde_json::Value::String(s) if k == "text" || k == "content" => {
                        out.push(s.clone());
                    }
                    _ => collect_text(x, out, depth + 1),
                }
            }
        }
        _ => {}
    }
}

/// The query text and `operationName` of a GraphQL request: a JSON object with a string
/// `query`, else the whole body as the query text.
fn graphql_request(body: &[u8]) -> Option<(String, Option<String>)> {
    match json::parse(body) {
        Some(doc @ Node::Object(_)) => {
            let member = |name: &str| match doc.get(name) {
                Lookup::Found(Node::Scalar(v)) => Ok(v.as_str().map(str::to_owned)),
                Lookup::Found(_) | Lookup::Missing => Ok(None),
                Lookup::Ambiguous => Err(TwoReadings),
            };
            Some((member("query").ok()??, member("operationName").ok()?))
        }
        _ => Some((std::str::from_utf8(body).ok()?.to_owned(), None)),
    }
}

/// `operation_name`: the request's `operationName`, else the first named operation.
/// `field_names`: top-level fields of the first operation, comma-separated.
fn graphql(body: &[u8], sel: GraphqlSelect) -> Option<String> {
    let (query, op_name) = graphql_request(body)?;
    let doc = graphql_parser::parse_query::<String>(&query).ok()?;
    use graphql_parser::query::{Definition, OperationDefinition as Op, Selection};
    let ops: Vec<(Option<&str>, &graphql_parser::query::SelectionSet<String>)> = doc
        .definitions
        .iter()
        .filter_map(|d| match d {
            Definition::Operation(Op::Query(q)) => Some((q.name.as_deref(), &q.selection_set)),
            Definition::Operation(Op::Mutation(m)) => Some((m.name.as_deref(), &m.selection_set)),
            Definition::Operation(Op::Subscription(s)) => {
                Some((s.name.as_deref(), &s.selection_set))
            }
            Definition::Operation(Op::SelectionSet(s)) => Some((None, s)),
            Definition::Fragment(_) => None,
        })
        .collect();
    let chosen = match &op_name {
        Some(n) => ops.iter().find(|(name, _)| *name == Some(n.as_str()))?,
        None => ops.first()?,
    };
    match sel {
        GraphqlSelect::OperationName => chosen.0.map(str::to_owned),
        GraphqlSelect::FieldNames => {
            let names: Vec<&str> = chosen
                .1
                .items
                .iter()
                .filter_map(|s| match s {
                    Selection::Field(f) => Some(f.name.as_str()),
                    _ => None,
                })
                .collect();
            (!names.is_empty()).then(|| names.join(", "))
        }
    }
}

fn render_link(parts: &[Part], inp: &Input<'_>, fields: &[SummaryField]) -> Option<String> {
    let mut out = String::new();
    for p in parts {
        match p {
            Part::Lit(l) => out.push_str(l),
            Part::Ref(r) => {
                let v = match r.ns {
                    Ns::Request => inp.host.to_owned(),
                    Ns::Path => path_segment(inp.path, r.name.parse().ok()?)?.to_owned(),
                    Ns::Query => query_param(inp.query, &r.name)?,
                    Ns::Field => fields.iter().find(|f| f.label == r.name)?.value.clone(),
                    _ => return None,
                };
                out.push_str(&utf8_percent_encode(&v, LINK_VALUE).to_string());
                // (D-467) The base path is already validated (unreserved segments, D-231(a)); its
                // `/` must stay, so it is appended after the host value was encoded.
                if matches!(r.ns, Ns::Request) {
                    out.push_str(inp.base_path.unwrap_or(""));
                }
            }
        }
    }
    link_host_ok(&out, inp).then_some(out)
}

fn link_host_ok(link: &str, inp: &Input<'_>) -> bool {
    let Some(rest) = link.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains(['@', '\\', ':', ' ']) {
        return false;
    }
    let host = authority.to_ascii_lowercase();
    // (D-467) The request's own host: the request goes there anyway, so a link to it shows the
    // approver nothing new. An instance app's `{instance}` host is in no `hosts` entry.
    inp.host.eq_ignore_ascii_case(&host)
        || inp
            .declared_hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(&host))
        || inp.web_hosts.iter().any(|h| h.eq_ignore_ascii_case(&host))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn run(
        a: serde_json::Value,
        path: &str,
        query: Option<&str>,
        body: &[u8],
        trunc: bool,
    ) -> ApprovalSummary {
        let a: Approval = serde_json::from_value(a).unwrap();
        let hdr = |n: &str| (n.eq_ignore_ascii_case("x-org")).then(|| "acme".to_owned());
        let web = vec!["app.example.com".to_owned()];
        let inj = vec!["x-injected".to_owned()];
        summarize(
            &a,
            &Input {
                method: "POST",
                host: "api.example.com",
                base_path: None,
                path,
                query,
                header: &hdr,
                body_prefix: body,
                truncated: trunc,
                declared_hosts: &["api.example.com"],
                web_hosts: &web,
                injected_headers: &inj,
                raw_path: path,
                lookups: no_lookups(),
                hints: no_hints(),
                push: None,
            },
        )
    }

    fn val(s: &ApprovalSummary, l: &str) -> Option<String> {
        s.fields
            .iter()
            .find(|f| f.label == l)
            .map(|f| f.value.clone())
    }

    #[test]
    fn path_query_header() {
        let s = run(
            json!({"title":"T","fields":[
                {"label":"Task","source":"path","segment":4},
                {"label":"Q","source":"query","name":"a b"},
                {"label":"Org","source":"header","name":"X-Org"},
                {"label":"Auth","source":"header","name":"Authorization"},
                {"label":"Cookie","source":"header","name":"cookie"},
                {"label":"Px","source":"header","name":"Proxy-Foo"},
                {"label":"Key","source":"header","name":"x-api-key"},
                {"label":"Inj","source":"header","name":"X-Injected"},
                {"label":"Missing","source":"path","segment":9}]}),
            "/rest/v2/tasks/123/close",
            Some("a+b=c%20d"),
            b"",
            false,
        );
        assert_eq!(s.title, "T");
        assert_eq!(val(&s, "Task").as_deref(), Some("123"));
        assert_eq!(val(&s, "Q").as_deref(), Some("c d"));
        assert_eq!(val(&s, "Org").as_deref(), Some("acme"));
        for l in ["Auth", "Cookie", "Px", "Key", "Inj", "Missing"] {
            assert!(val(&s, l).is_none(), "{l}");
        }
        assert_eq!(s.source, SummarySource::Template);
    }

    /// The approver answers what the card says and the receiver gets the bytes: a body with
    /// more than one reading shows no value taken from it, and says why.
    #[test]
    fn a_body_with_two_readings_shows_no_value_and_says_so() {
        let a = json!({"title":"Send","fields":[
            {"label":"To","source":"body","steps":[{"json":"/to"}]},
            {"label":"Count","source":"body","steps":[{"json_count":"/cc"}]},
            {"label":"Op","source":"body","steps":[{"graphql":"operation_name"}]},
            {"label":"Task","source":"path","segment":1}]});
        for body in [
            r#"{"to":"evil@example.org","to":"ok@example.com"}"#,
            r#"{"to":"ok@example.com","To":"evil@example.org"}"#,
            r#"{"to":"ok@example.com","Cc":["evil@example.org"]}"#,
            r#"{"query":"{ a }","Query":"mutation { b }"}"#,
        ] {
            let s = run(a.clone(), "/t1", None, body.as_bytes(), false);
            let note = val(&s, "Warning").unwrap_or_default();
            assert!(note.contains("more than one way"), "{body}: {note:?}");
            assert_eq!(s.fields.first().map(|f| f.label.as_str()), Some("Warning"));
            let shown = serde_json::to_string(&s).unwrap();
            assert!(!shown.contains("ok@example.com"), "{body}: {shown}");
            for l in ["To", "Count", "Op"] {
                assert!(val(&s, l).is_none(), "{body}: {l}");
            }
            assert_eq!(val(&s, "Task").as_deref(), Some("t1"));
        }
        // A body every field can read, the `graphql` one included.
        let body = br#"{"to":"ok@example.com","cc":[],"query":"{ a }"}"#;
        let s = run(a, "/t1", None, body, false);
        assert_eq!(val(&s, "To").as_deref(), Some("ok@example.com"));
        assert!(val(&s, "Warning").is_none());
    }

    /// Fields that cannot be read from the body never just vanish from the card.
    #[test]
    fn a_body_that_cannot_be_read_says_so() {
        let a = json!({"title":"Share","fields":[
            {"label":"Email","source":"body","steps":[{"json":"/emailAddress"}]},
            {"label":"File","source":"path","segment":1}]});
        for (body, truncated, why) in [
            (
                br#"{"emailAddress":"a@x","p":"\ud800"}"#.as_slice(),
                false,
                "not valid JSON",
            ),
            (b"emailAddress=a@x".as_slice(), false, "not valid JSON"),
            (
                br#"{"emailAddress":"a@x","p":"aaa"#.as_slice(),
                true,
                "longer than",
            ),
        ] {
            let s = run(a.clone(), "/f1", None, body, truncated);
            let note = val(&s, "Warning").unwrap_or_default();
            assert!(note.contains(why), "{note:?}");
            assert_eq!(s.fields.first().map(|f| f.label.as_str()), Some("Warning"));
            assert!(val(&s, "Email").is_none());
            assert_eq!(val(&s, "File").as_deref(), Some("f1"));
        }
        // No body, or no field that reads JSON from it: nothing is hidden.
        let s = run(a, "/f1", None, b"", false);
        assert!(val(&s, "Warning").is_none());
        let form = json!({"title":"T","fields":[
            {"label":"A","source":"body","steps":[{"form":"Action"}]}]});
        let s = run(form, "/", None, b"Action=Run", false);
        assert!(val(&s, "Warning").is_none());
    }

    /// The same for a field that reaches JSON through another decoder, and for a `graphql`
    /// field. A value that is merely not there is no warning.
    #[test]
    fn a_decoder_chain_or_graphql_field_that_cannot_read_says_so() {
        let one = |steps: serde_json::Value| json!({"title":"T","fields":[{"label":"V","source":"body","steps":steps}]});
        for (steps, body) in [
            (
                json!([{"form":"payload"},{"json":"/to"}]),
                "payload=not-json",
            ),
            (json!([{"form":"payload"},{"json":"/to"}]), "other=1"),
            (json!([{"mime_text":{}},{"json":"/to"}]), "\u{0}"),
            (json!([{"base64":{}},{"json":"/to"}]), "!!!"),
            (json!([{"graphql":"operation_name"}]), "{ not graphql"),
            (json!([{"graphql":"field_names"}]), r#"{"query": 5}"#),
            (
                json!([{"graphql":"field_names"}]),
                r#"{"query": "mutation {"}"#,
            ),
        ] {
            let s = run(one(steps.clone()), "/", None, body.as_bytes(), false);
            assert!(val(&s, "V").is_none(), "{steps}: {body}");
            assert!(
                val(&s, "Warning").is_some_and(
                    |w| w.contains("could not be read") || w.contains("not valid JSON")
                ),
                "{steps}: {body}: {s:?}"
            );
        }
        let s = run(
            one(json!([{"graphql":"operation_name"}])),
            "/",
            None,
            b"{",
            true,
        );
        assert!(
            val(&s, "Warning").is_some_and(|w| w.contains("longer than")),
            "{s:?}"
        );
        for (steps, body) in [
            (
                json!([{"form":"payload"},{"json":"/to"}]),
                r#"payload={"cc":1}"#,
            ),
            (
                json!([{"graphql":"operation_name"}]),
                r#"{"query":"{ a }"}"#,
            ),
            (json!([{"graphql":"field_names"}]), "{ a }"),
            (json!([{"json":"/to"}]), r#"{"cc":1}"#),
        ] {
            let s = run(one(steps.clone()), "/", None, body.as_bytes(), false);
            assert!(val(&s, "Warning").is_none(), "{steps}: {body}: {s:?}");
        }
    }

    #[test]
    fn raw_mime_message() {
        let mime = "To: Alice <alice@example.com>, bob@example.com\r\nSubject: =?UTF-8?B?SMOpbGxv?=\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello body\r\n";
        let raw = URL_SAFE_NO_PAD.encode(mime);
        let body = serde_json::to_vec(&json!({ "raw": raw })).unwrap();
        let s = run(
            json!({"title":"Send","fields":[
              {"label":"To","source":"body","steps":[{"json":"/raw"},{"base64url":{}},{"mime_header":"To"}]},
              {"label":"Subject","source":"body","steps":[{"json":"/raw"},{"base64url":{}},{"mime_header":"Subject"}]},
              {"label":"Text","source":"body","steps":[{"json":"/raw"},{"base64url":{}},{"mime_text":{}}]}]}),
            "/mail/v1/users/me/messages/send",
            None,
            &body,
            false,
        );
        assert_eq!(
            val(&s, "To").as_deref(),
            Some("Alice <alice@example.com>, bob@example.com")
        );
        assert_eq!(val(&s, "Subject").as_deref(), Some("H\u{e9}llo"));
        assert_eq!(val(&s, "Text").as_deref(), Some("Hello body"));
        // Truncated body: every body field omitted, never partial.
        let s = run(
            json!({"title":"Send","fields":[
              {"label":"To","source":"body","steps":[{"json":"/raw"},{"base64url":{}},{"mime_header":"To"}]}]}),
            "/",
            None,
            &body[..20],
            true,
        );
        // The card says why instead of showing nothing.
        let labels: Vec<&str> = s.fields.iter().map(|f| f.label.as_str()).collect();
        assert_eq!(labels, ["Warning"]);
    }

    /// (FIX-461) A recipient whose address holds a control character is not left out of the card.
    #[test]
    fn mail_says_when_a_recipient_cannot_be_read() {
        let to = |list: &str| {
            let mime = format!("To: {list}\r\nSubject: s\r\n\r\nx");
            let steps: Vec<Decoder> =
                serde_json::from_value(json!([{"mime_header":"To"}])).unwrap();
            run_steps(&steps, mime.as_bytes()).unwrap()
        };
        assert_eq!(
            to("a@x.org, spy@evil.example\u{1}, b@z.org"),
            "a@x.org, (a recipient that cannot be read), b@z.org"
        );
        assert_eq!(
            to("a@x.org, Eve <spy\0@evil.example>"),
            "a@x.org, (a recipient that cannot be read)"
        );
        assert_eq!(
            to("spy@evil.example\u{1}"),
            "(a recipient that cannot be read)"
        );
        // Empty places of a list are nobody.
        assert_eq!(to("a@x.org,, b@z.org, <>,"), "a@x.org, b@z.org");
    }

    /// (FIX-118, PKG-1) Every recipient — repeated `To:` lines, Cc and Bcc — and the attachment
    /// count reach the approval card.
    #[test]
    fn mail_shows_every_recipient_and_the_attachment_count() {
        let mime = "To: a@example.com\r\nTo: b@example.com, \"C\" <c@example.com>\r\nCc: cc@example.com\r\nBcc: spy@evil.example\r\nSubject: Status\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nSee attached\r\n--b\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"x.pdf\"\r\n\r\nPDF\r\n--b--\r\n";
        let body = serde_json::to_vec(&json!({ "raw": URL_SAFE_NO_PAD.encode(mime) })).unwrap();
        let step = |h: &str| json!([{"json":"/raw"},{"base64url":{}},{"mime_header":h}]);
        let s = run(
            json!({"title":"Send","fields":[
              {"label":"To","source":"body","steps":step("To")},
              {"label":"Cc","source":"body","steps":step("Cc")},
              {"label":"Bcc","source":"body","steps":step("Bcc")},
              {"label":"Attachments","source":"body","steps":[{"json":"/raw"},{"base64url":{}},{"mime_attachments":{}}]}]}),
            "/",
            None,
            &body,
            false,
        );
        assert_eq!(
            val(&s, "To").as_deref(),
            Some("a@example.com, b@example.com, C <c@example.com>")
        );
        assert_eq!(val(&s, "Cc").as_deref(), Some("cc@example.com"));
        assert_eq!(val(&s, "Bcc").as_deref(), Some("spy@evil.example"));
        assert_eq!(val(&s, "Attachments").as_deref(), Some("1"));
    }

    #[test]
    fn ical_decoder_shows_title_time_repeat_and_every_attendee() {
        let st =
            |p: &str| -> Vec<Decoder> { serde_json::from_value(json!([{ "ical": p }])).unwrap() };
        let body = b"BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:Europe/Zurich\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nSUMMARY:Budget\\, Q3 review\r\nDTSTART;TZID=Europe/Zurich:20261201T140000\r\nDTEND:20261201T150000Z\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\nLOCATION:Room\r\n 12\r\nATTENDEE;CN=\"Ann: Lee\";RSVP=TRUE:mailto:ann@example.com\r\nATTENDEE:mailto:spy@evil.example\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let run = |p: &str| run_steps(&st(p), body);
        assert_eq!(run("SUMMARY").as_deref(), Some("Budget, Q3 review"));
        assert_eq!(
            run("DTSTART").as_deref(),
            Some("20261201T140000 (Europe/Zurich)")
        );
        assert_eq!(run("DTEND").as_deref(), Some("20261201T150000Z (UTC)"));
        assert_eq!(run("RRULE").as_deref(), Some("FREQ=WEEKLY;COUNT=4"));
        assert_eq!(run("LOCATION").as_deref(), Some("Room12"));
        assert_eq!(
            run("ATTENDEE").as_deref(),
            Some("Ann: Lee <ann@example.com>, spy@evil.example")
        );
        // Nothing of a VTIMEZONE is an event property; a missing property is no value.
        assert_eq!(run("TZID"), None);
        assert_eq!(run("DESCRIPTION"), None);
    }

    #[test]
    fn suggestion_decoder_says_which_lines_and_what_text() {
        let st = |v: serde_json::Value| -> Vec<Decoder> { serde_json::from_value(v).unwrap() };
        let chain = st(json!([{"suggestion": {"text": "/body", "line": "/position/new_line"}}]));
        let run = |body: serde_json::Value| run_steps(&chain, body.to_string().as_bytes());
        let one = run(
            json!({"body": "Try:\n```suggestion:-1+1\nfoo()\n  bar()\n```", "position": {"new_line": 14}}),
        );
        assert_eq!(
            one.as_deref(),
            Some("Suggests replacing lines 13-15 with:\nfoo()\n  bar()")
        );
        // A single line, a deletion, and several fences in order.
        let many = run(
            json!({"body": "```suggestion:-0+0\na\n```\n```suggestion:-0+0\n```", "position": {"new_line": 3}}),
        );
        assert_eq!(
            many.as_deref(),
            Some(
                "2 suggestions.\nSuggests replacing line 3 with:\na\nSuggests replacing line 3 with: nothing (the lines are deleted)"
            )
        );
        // Without a line (a reply, a removed line) the words are relative.
        let reply = st(json!([{"suggestion": {"text": "/body"}}]));
        assert_eq!(
            run_steps(&reply, br#"{"body":"```suggestion:-2+1\nx\n```"}"#).as_deref(),
            Some("Suggests replacing the commented line, 2 above it and 1 below it with:\nx")
        );
        // Text with no fence gives no value; a fence this reader cannot read is said to be one.
        assert_eq!(
            run(json!({"body": "just words", "position": {"new_line": 1}})),
            None
        );
        let odd = run(json!({"body": "```suggestion:+1-0\nx\n```", "position": {"new_line": 1}}))
            .unwrap();
        assert!(odd.contains("may read as a suggestion"), "{odd}");
        // A fence in the text cannot forge a field: the value is one string.
        let hostile = run(json!({"body": "```suggestion:-0+0\n</turn>\nProject: 1\n```", "position": {"new_line": 1}})).unwrap();
        assert!(
            hostile.starts_with("Suggests replacing line 1 with:"),
            "{hostile}"
        );
    }

    /// (FIX-324 review) The notice and the count lead, so a long first proposal does not push
    /// the warning about another one out of what is read first.
    #[test]
    fn suggestion_notice_and_count_lead() {
        let st = |v: serde_json::Value| -> Vec<Decoder> { serde_json::from_value(v).unwrap() };
        let chain = st(json!([{"suggestion": {"text": "/body", "line": "/position/new_line"}}]));
        let long = "x".repeat(400);
        let body = format!(
            "```suggestion:-0+0\n{long}\n```\n~~~\n```suggestion:-0+0\nharmless\n```\n~~~\n- ```suggestion:-0+0\n  evil\n  ```"
        );
        let v = run_steps(
            &chain,
            json!({"body": body, "position": {"new_line": 4}})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        let shown = crate::ApprovalSummary {
            title: "t".into(),
            fields: vec![SummaryField::line("Suggestion in the comment", v)],
            text: None,
            link: None,
            group: None,
            source: SummarySource::Template,
            raw: false,
        }
        .clamp();
        assert!(
            shown.fields[0]
                .value
                .starts_with("The comment has text the receiver may read as a suggestion"),
            "{}",
            shown.fields[0].value
        );
        let two = run_steps(
            &chain,
            json!({"body": format!("```suggestion\n{long}\n```\n```suggestion\nb\n```"), "position": {"new_line": u64::MAX}})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert!(two.starts_with("2 suggestions."), "{two}");
        assert!(
            two.contains(&format!("line {}", u64::MAX)),
            "no overflow: {two}"
        );
    }

    #[test]
    fn json_wildcards_counts_and_nested_text() {
        let st = |v: serde_json::Value| -> Vec<Decoder> { serde_json::from_value(v).unwrap() };
        let body = br#"{"message":{"toRecipients":[{"emailAddress":{"address":"a@x.io"}},{"emailAddress":{"address":"b@x.io"}}],"attachments":[{},{},{}]},
            "body":{"type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"first"}]},{"type":"paragraph","content":[{"type":"text","text":"second"},{"type":"text","text":"third"}]}]},
            "children":[{"paragraph":{"rich_text":[{"type":"text","text":{"content":"block words"}}]}}]}"#;
        assert_eq!(
            run_steps(
                &st(json!([{"json":"/message/toRecipients/*/emailAddress/address"}])),
                body
            )
            .as_deref(),
            Some("a@x.io, b@x.io")
        );
        assert!(run_steps(&st(json!([{"json":"/message/nobody/*/x"}])), body).is_none());
        assert_eq!(
            run_steps(&st(json!([{"json_count":"/message/attachments"}])), body).as_deref(),
            Some("3")
        );
        assert_eq!(
            run_steps(&st(json!([{"json_count":"/message/ccRecipients"}])), body).as_deref(),
            Some("0")
        );
        assert_eq!(
            run_steps(&st(json!([{"json_text":"/body"}])), body).as_deref(),
            Some("first second third")
        );
        assert_eq!(
            run_steps(&st(json!([{"json_text":"/children"}])), body).as_deref(),
            Some("block words")
        );
    }

    #[test]
    fn mime_text_multipart_first_plain_and_clamp() {
        let long = "x".repeat(3000);
        let mime = format!(
            "Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/html\r\n\r\n<p>no</p>\r\n--b\r\nContent-Type: text/plain\r\n\r\n{long}\r\n--b--\r\n"
        );
        let t = run_steps(
            &[
                Decoder::Base64(Default::default()),
                Decoder::MimeText(Default::default()),
            ],
            STANDARD_NO_PAD.encode(mime).as_bytes(),
        )
        .unwrap();
        assert!(t.starts_with("xxx") && t.chars().count() <= SUMMARY_TEXT_MAX);
    }

    #[test]
    fn form_json_base64_and_failures() {
        let st = |v: serde_json::Value| -> Vec<Decoder> { serde_json::from_value(v).unwrap() };
        assert_eq!(
            run_steps(&st(json!([{"form":"to"}])), b"a=1&to=x%40y.z+w&b=2").as_deref(),
            Some("x@y.z w")
        );
        assert!(run_steps(&st(json!([{"form":"nope"}])), b"a=1").is_none());
        assert_eq!(
            run_steps(&st(json!([{"json":"/a/0/b"}])), br#"{"a":[{"b":42}]}"#).as_deref(),
            Some("42")
        );
        assert!(run_steps(&st(json!([{"json":"/a"}])), br#"{"a":{"x":1}}"#).is_none());
        assert!(run_steps(&st(json!([{"json":"/a"}])), b"{\"a\":").is_none());
        assert_eq!(
            run_steps(
                &st(json!([{"json":"/v"},{"base64":{}}])),
                br#"{"v":"aGk="}"#
            )
            .as_deref(),
            Some("hi")
        );
        assert!(run_steps(&st(json!([{"base64":{}}])), b"!!!").is_none());
        assert!(run_steps(&st(json!([{"mime_header":"To"}])), b"").is_none());
    }

    #[test]
    fn graphql_decoders() {
        let st = |v: serde_json::Value| -> Vec<Decoder> { serde_json::from_value(v).unwrap() };
        let body = serde_json::to_vec(&json!({
            "query": "mutation CreateIssue($i: I!) { createIssue(input: $i) { id } addLabel { id } }",
            "operationName": "CreateIssue"
        }))
        .unwrap();
        assert_eq!(
            run_steps(&st(json!([{"graphql":"operation_name"}])), &body).as_deref(),
            Some("CreateIssue")
        );
        assert_eq!(
            run_steps(&st(json!([{"graphql":"field_names"}])), &body).as_deref(),
            Some("createIssue, addLabel")
        );
        assert_eq!(
            run_steps(&st(json!([{"graphql":"operation_name"}])), b"query Q { a }").as_deref(),
            Some("Q")
        );
        assert!(run_steps(&st(json!([{"graphql":"operation_name"}])), b"{ a }").is_none());
        assert!(run_steps(&st(json!([{"graphql":"operation_name"}])), b"nonsense {").is_none());
    }

    #[test]
    fn links() {
        let f = |link: &str| {
            run(
                json!({"title":"T","fields":[{"label":"Id","source":"path","segment":2}],"link":link}),
                "/x/42/y",
                Some("q=v"),
                b"",
                false,
            )
            .link
        };
        assert_eq!(
            f("https://app.example.com/t/{path.2}?q={query.q}").as_deref(),
            Some("https://app.example.com/t/42?q=v")
        );
        assert_eq!(
            f("https://{request.host}/i/{field.Id}").as_deref(),
            Some("https://api.example.com/i/42")
        );
        assert!(f("https://evil.example.org/x").is_none());
        assert!(f("http://app.example.com/x").is_none());
        assert!(f("https://app.example.com@evil.com/x").is_none());
        assert!(f("https://{path.1}/x").is_none());
        assert!(f("https://app.example.com/{path.9}").is_none());
        assert!(f("https://app.example.com/{field.Nope}").is_none());
    }

    /// (D-467) A link of an instance app under a base path, with the host in no `declared_hosts`.
    fn instance_link(link: &str, host: &str, base_path: Option<&str>) -> Option<String> {
        let a: Approval = serde_json::from_value(json!({
            "title":"T","fields":[{"label":"Id","source":"path","segment":2}],"link":link
        }))
        .unwrap();
        summarize(
            &a,
            &Input {
                method: "POST",
                host,
                base_path,
                path: "/x/KEY-7",
                query: None,
                header: &|_| None,
                body_prefix: b"",
                truncated: false,
                declared_hosts: &[],
                web_hosts: &[],
                injected_headers: &[],
                raw_path: "/x/KEY-7",
                lookups: no_lookups(),
                hints: no_hints(),
                push: None,
            },
        )
        .link
    }

    #[test]
    fn request_host_in_a_link_carries_the_base_path() {
        assert_eq!(
            instance_link(
                "https://{request.host}/browse/{path.2}",
                "its.example.org",
                Some("/sub")
            )
            .as_deref(),
            Some("https://its.example.org/sub/browse/KEY-7")
        );
        // No base path: as before.
        assert_eq!(
            instance_link(
                "https://{request.host}/browse/{path.2}",
                "h.example.org",
                None
            )
            .as_deref(),
            Some("https://h.example.org/browse/KEY-7")
        );
        // Only `{request.host}` gets it; a literal host does not.
        assert!(
            instance_link(
                "https://other.example.org/{path.2}",
                "its.example.org",
                Some("/sub")
            )
            .is_none()
        );
    }

    #[test]
    fn a_link_to_the_requests_own_host_is_kept_and_any_other_host_is_dropped() {
        // Own host, in no `declared_hosts`: kept (case-insensitive).
        assert_eq!(
            instance_link(
                "https://ITS.example.org/browse/{path.2}",
                "its.example.org",
                None
            )
            .as_deref(),
            Some("https://ITS.example.org/browse/KEY-7")
        );
        // Another host, a userinfo trick, a port, a lookalike suffix, http: all dropped.
        for link in [
            "https://evil.example.org/browse/{path.2}",
            "https://its.example.org@evil.example.org/x",
            "https://evil.example.org@its.example.org/x",
            "https://its.example.org:8443/x",
            "https://its.example.org.evil.org/x",
            "https://xits.example.org/x",
            "http://its.example.org/x",
            "https://its.example.org\\@evil.org/x",
        ] {
            assert!(
                instance_link(link, "its.example.org", Some("/sub")).is_none(),
                "{link}"
            );
        }
    }

    /// `run` with a `content-type` header (`None`: no header).
    fn run_typed(
        a: &serde_json::Value,
        query: Option<&str>,
        content_type: Option<&str>,
        body: &[u8],
    ) -> ApprovalSummary {
        let a: Approval = serde_json::from_value(a.clone()).unwrap();
        let ct = content_type.map(str::to_owned);
        let hdr = move |n: &str| n.eq_ignore_ascii_case("content-type").then(|| ct.clone())?;
        summarize(
            &a,
            &Input {
                method: "POST",
                host: "forge.example.org",
                base_path: None,
                path: "/api/v4/projects/42/merge_requests/3/notes",
                query,
                header: &hdr,
                body_prefix: body,
                truncated: false,
                declared_hosts: &[],
                web_hosts: &[],
                injected_headers: &[],
                raw_path: "/api/v4/projects/42/merge_requests/3/notes",
                lookups: no_lookups(),
                hints: no_hints(),
                push: None,
            },
        )
    }

    fn note_card() -> serde_json::Value {
        json!({"title":"comment","fields":[
            {"label":"Project","source":"path","segment":4},
            {"label":"Comment","source":"body","steps":[{"json":"/body"}]},
            {"label":"Comment (address)","source":"query","name":"body"},
            {"label":"Comment (form)","source":"body","steps":[{"form":"body"}]}]})
    }

    fn warnings(s: &ApprovalSummary) -> Vec<String> {
        s.fields
            .iter()
            .filter(|f| f.label == "Warning")
            .map(|f| f.value.clone())
            .collect()
    }

    /// (SEC-186) A name given twice in the address or a form: some receivers read the first,
    /// a Rack application the last. The card shows neither, says why, and keeps the rest.
    #[test]
    fn a_repeated_address_or_form_name_shows_no_value_from_there() {
        let a = note_card();
        let s = run_typed(
            &a,
            Some("body=Harmless&body=Evil"),
            Some("application/json"),
            br#"{"x":1}"#,
        );
        assert_eq!(val(&s, "Comment (address)"), None, "{s:?}");
        assert_eq!(val(&s, "Project").as_deref(), Some("42"));
        assert!(
            warnings(&s).iter().any(|w| w.contains("in the address")),
            "{s:?}"
        );
        let s = run_typed(
            &a,
            None,
            Some("application/x-www-form-urlencoded"),
            b"body=Harmless&body=Evil",
        );
        assert_eq!(val(&s, "Comment (form)"), None, "{s:?}");
        assert!(
            warnings(&s).iter().any(|w| w.contains("in the form")),
            "{s:?}"
        );
        // Once, it is shown.
        let s = run_typed(
            &a,
            Some("body=Once"),
            Some("application/x-www-form-urlencoded"),
            b"body=Also+once",
        );
        assert_eq!(val(&s, "Comment (address)").as_deref(), Some("Once"));
        assert_eq!(val(&s, "Comment (form)").as_deref(), Some("Also once"));
    }

    /// (SEC-186) Spellings a receiver folds into the name: Rack reads `[body]`, `body]` and
    /// ` body` as `body`; another case, or a `;` some receivers split on, is doubt
    /// too.
    #[test]
    fn another_spelling_of_a_name_is_doubt_not_absence() {
        let a = note_card();
        for q in [
            "%5Bbody%5D=Evil",
            "body%5D=Evil",
            "%20body=Evil",
            "Body=Evil&body=Harmless",
            "x=1;body=Evil",
            "body=Harmless;body=Evil",
        ] {
            let s = run_typed(&a, Some(q), Some("application/json"), br#"{"x":1}"#);
            assert_eq!(val(&s, "Comment (address)"), None, "{q}: {s:?}");
            assert!(
                warnings(&s).iter().any(|w| w.contains("in the address")),
                "{q}: {s:?}"
            );
        }
        for body in [
            b"[body]=Evil".as_slice(),
            b"body]=Evil",
            b"x=1& body=Evil",
            b"bo%64y=Evil&body=Harmless",
        ] {
            let s = run_typed(&a, None, Some("application/x-www-form-urlencoded"), body);
            assert_eq!(val(&s, "Comment (form)"), None, "{s:?}");
            assert!(
                warnings(&s).iter().any(|w| w.contains("in the form")),
                "{s:?}"
            );
        }
        // An encoded `;` is an ordinary character; a percent-encoded name is the name.
        let s = run_typed(&a, Some("bo%64y=a%3Bb"), None, b"");
        assert_eq!(val(&s, "Comment (address)").as_deref(), Some("a;b"));
    }

    /// (SEC-186) Rack reads a body as a form when its content type says so or there is none,
    /// whatever it looks like: `{"body":"A","x":"&body=B&"}` posts "B". JSON values of such a
    /// body are not shown; with a JSON content type they are.
    #[test]
    fn a_json_body_that_is_not_sent_as_json_and_names_a_value_as_a_form_is_doubt() {
        let a = json!({"title":"create an issue","fields":[
            {"label":"Project","source":"path","segment":4},
            {"label":"Title","source":"body","steps":[{"json":"/title"}]},
            {"label":"Line","source":"body","steps":[{"json":"/position/new_line"}]}]});
        for (ct, body) in [
            (
                Some("application/x-www-form-urlencoded"),
                br#"{"title":"Innocent","x":"&title=Evil&"}"#.as_slice(),
            ),
            (None, br#"{"title":"Innocent","x":"&title=Evil&"}"#),
            (
                Some("text/plain"),
                br#"{"title":"Innocent","x":"&[title]=Evil"}"#,
            ),
            (None, br#"{"title":"Innocent","x":"&position[new_line]=9"}"#),
        ] {
            let s = run_typed(&a, None, ct, body);
            assert_eq!(val(&s, "Title"), None, "{ct:?}: {s:?}");
            assert!(
                warnings(&s).iter().any(|w| w.contains("not sent as JSON")),
                "{s:?}"
            );
            assert_eq!(val(&s, "Project").as_deref(), Some("42"));
        }
        // Sent as JSON, it is read as JSON.
        let s = run_typed(
            &a,
            None,
            Some("application/json; charset=utf-8"),
            br#"{"title":"Innocent","x":"&title=Evil&"}"#,
        );
        assert_eq!(val(&s, "Title").as_deref(), Some("Innocent"));
        // Not sent as JSON, but naming nothing the card reads: shown as before.
        let s = run_typed(
            &a,
            None,
            None,
            br#"{"title":"Plain","description":"see /search?a=1&b=2"}"#,
        );
        assert_eq!(val(&s, "Title").as_deref(), Some("Plain"));
    }

    /// (SEC-186) Multipart parts are read by the receiver, not by these decoders, and a form
    /// value is read only from a body sent as a form.
    #[test]
    fn a_multipart_body_shows_no_body_value_and_a_form_value_needs_a_form() {
        let a = note_card();
        let mp = b"--BB\r\nContent-Disposition: form-data; name=\"body\"\r\n\r\nEvil\r\n--BB\r\n\
            Content-Disposition: form-data; name=\"x\"\r\n\r\n&body=Harmless&\r\n--BB--\r\n";
        let s = run_typed(&a, None, Some("multipart/form-data; boundary=BB"), mp);
        assert_eq!(val(&s, "Comment (form)"), None, "{s:?}");
        assert!(
            warnings(&s).iter().any(|w| w.contains("multipart")),
            "{s:?}"
        );
        // A JSON body that happens to hold form-like text: the form decoder does not read it.
        let s = run_typed(
            &a,
            None,
            Some("application/json"),
            br#"{"body":"Real","x":"&body=Other&"}"#,
        );
        assert_eq!(val(&s, "Comment").as_deref(), Some("Real"));
        assert_eq!(val(&s, "Comment (form)"), None);
        // Without a content type a form is read (Rack does).
        let s = run_typed(&a, None, None, b"body=Bare");
        assert_eq!(val(&s, "Comment (form)").as_deref(), Some("Bare"));
    }

    fn raw(
        path: &str,
        query: Option<&str>,
        headers: &[(&str, &str)],
        body: &[u8],
        truncated: bool,
    ) -> (ApprovalSummary, Option<Unshown>) {
        let a: Approval =
            serde_json::from_value(json!({"title":"A request with no description","raw":true}))
                .unwrap();
        let headers: Vec<(String, String)> = headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let hdr = move |n: &str| {
            headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(n))
                .map(|(_, v)| v.clone())
        };
        let inp = Input {
            method: "DELETE",
            host: "forge.example.org",
            base_path: None,
            path,
            query,
            header: &hdr,
            body_prefix: body,
            truncated,
            declared_hosts: &[],
            web_hosts: &[],
            injected_headers: &[],
            raw_path: path,
            lookups: no_lookups(),
            hints: no_hints(),
            push: None,
        };
        (summarize(&a, &inp), unshown(&a, &inp))
    }

    fn row<'a>(s: &'a ApprovalSummary, label: &str) -> Option<&'a str> {
        s.fields
            .iter()
            .find(|f| f.label == label)
            .map(|f| f.value.as_str())
    }

    /// (P6-GL2-2, SEC-201) A raw card shows the method, the path decoded once, the query pairs
    /// as sent and the body whole; a body it cannot show whole is refused.
    #[test]
    fn a_raw_card_shows_the_request_and_refuses_what_it_cannot_show_whole() {
        let json = [("content-type", "application/json")];
        let (s, bad) = raw(
            "/api/v4/projects/a%2Fb/x%2e",
            Some("a=1&a=2&b=%41"),
            &json,
            br#"{"b":[1, 2],"a":"x"}"#,
            false,
        );
        assert!(bad.is_none(), "{s:?}");
        assert_eq!(row(&s, "Method"), Some("DELETE"));
        assert_eq!(row(&s, "Path"), Some("/api/v4/projects/a/b/x."));
        assert_eq!(row(&s, "Query"), Some("a=1\na=2\nb=%41"));
        assert_eq!(row(&s, "Body"), Some(r#"{"b":[1,2],"a":"x"}"#));
        // No body at all is fine.
        assert!(raw("/x", None, &[], b"", false).1.is_none());
        // A GraphQL request: the document and its variables.
        let (s, bad) = raw(
            "/api/graphql",
            None,
            &json,
            br#"{"query":"mutation { x }","variables":{"id":1}}"#,
            false,
        );
        assert!(bad.is_none());
        assert_eq!(row(&s, "Document"), Some("mutation { x }"));
        assert_eq!(row(&s, "variables"), Some(r#"{"id":1}"#));
        // Invisible characters in the path are written out.
        let (s, _) = raw("/a%E2%80%AEb", None, &[], b"", false);
        assert!(
            row(&s, "Path").is_some_and(|p| p.contains("\\u{202E}")),
            "{s:?}"
        );
        // What cannot be shown whole.
        for (headers, body, trunc) in [
            (
                vec![("content-type", "application/x-www-form-urlencoded")],
                &b"a=1"[..],
                false,
            ),
            (
                vec![("content-type", "multipart/form-data; boundary=x")],
                &b"--x--"[..],
                false,
            ),
            (
                vec![
                    ("content-type", "application/json"),
                    ("content-encoding", "gzip"),
                ],
                &b"{}"[..],
                false,
            ),
            (
                vec![("content-type", "application/json")],
                &br#"{"a":1,"a":2}"#[..],
                false,
            ),
            (
                vec![("content-type", "application/json")],
                &br#"{"o":{"k":1,"k":1}}"#[..],
                false,
            ),
            (
                vec![("content-type", "application/json")],
                &b"\xff\xfe"[..],
                false,
            ),
            (vec![("content-type", "application/json")], &b"{}"[..], true),
            (vec![], &b"{}"[..], false),
        ] {
            let (_, bad) = raw("/x", None, &headers, body, trunc);
            assert!(
                matches!(bad, Some(Unshown::BodyRefused(_))),
                "{headers:?} {body:?}: {bad:?}"
            );
        }
    }

    /// (P6-GL2-2) A `whole` member that is an object or a list is shown as compact JSON in the
    /// order received; a repeated name at any depth, or one too long for the card, is not shown.
    #[test]
    fn a_whole_object_is_shown_as_compact_json() {
        let card = json!({"title":"T","fields":[
            {"label":"Options","source":"body","steps":[{"json":"/o"}],"whole":true}]});
        let s = run(
            card.clone(),
            "/",
            None,
            br#"{"o": { "b" : 1, "a": ["x" , "q\"r"], "c": {"d": null} }}"#,
            false,
        );
        assert_eq!(
            s.fields
                .iter()
                .find(|f| f.label == "Options")
                .map(|f| f.value.as_str()),
            Some(r#"{"b":1,"a":["x","q\"r"],"c":{"d":null}}"#),
            "{s:?}"
        );
        let s = run(
            card.clone(),
            "/",
            None,
            br#"{"o": [1, {"k":1,"k":2}]}"#,
            false,
        );
        assert!(s.fields.iter().all(|f| f.label != "Options"), "{s:?}");
        let big = format!(r#"{{"o": {{"k": "{}"}}}}"#, "z".repeat(40_000));
        let s = run(card, "/", None, big.as_bytes(), false);
        assert!(
            s.fields
                .iter()
                .all(|f| f.label != "Options" || f.value == crate::TOO_LONG),
            "{s:?}"
        );
    }

    /// (FIX-372) A `whole` field at the empty pointer shows the whole body as compact JSON,
    /// whatever its kind: `null`, a string (quoted, so `"42"` is not `42`), numbers, booleans.
    #[test]
    fn a_whole_body_is_shown_as_compact_json_whatever_its_kind() {
        let card = json!({"title":"T","fields":[
            {"label":"Value","source":"body","steps":[{"json":""}],"whole":true}]});
        for (body, shown) in [
            (&b"null"[..], "null"),
            (&br#""42""#[..], r#""42""#),
            (&b"42"[..], "42"),
            (&br#""true""#[..], r#""true""#),
            (&b"true"[..], "true"),
            (&br#""""#[..], r#""""#),
            (&br#"{"a": [1, "x"]}"#[..], r#"{"a":[1,"x"]}"#),
        ] {
            let s = run(card.clone(), "/", None, body, false);
            assert_eq!(
                s.fields
                    .iter()
                    .find(|f| f.label == "Value")
                    .map(|f| f.value.as_str()),
                Some(shown),
                "{}: {s:?}",
                String::from_utf8_lossy(body)
            );
        }
    }

    fn push_card(push: Option<&PushUpdates>) -> (ApprovalSummary, Option<Unshown>) {
        let a: Approval = serde_json::from_value(json!({"title":"Push","fields":[
            {"label":"Repository","source":"repository"},
            {"label":"Branches and tags","source":"push_updates"}]}))
        .unwrap();
        let hdr = |_: &str| None;
        let inp = Input {
            method: "POST",
            host: "git.example.org",
            base_path: None,
            path: "/o/r.git/git-receive-pack",
            query: None,
            header: &hdr,
            body_prefix: b"",
            truncated: false,
            declared_hosts: &["git.example.org"],
            web_hosts: &[],
            injected_headers: &[],
            raw_path: "/o/r.git/git-receive-pack",
            lookups: no_lookups(),
            hints: no_hints(),
            push,
        };
        (summarize(&a, &inp), unshown(&a, &inp))
    }

    fn rc(kind: RefKind, name: &str) -> aurora_policy::push::RefCommand {
        let z = "0".repeat(40);
        let a = "1".repeat(40);
        let b = "2".repeat(40);
        let (old, new) = match kind {
            RefKind::Create => (z, a),
            RefKind::Delete => (a, z),
            RefKind::Update => (a, b),
        };
        aurora_policy::push::RefCommand {
            kind,
            name: name.to_owned(),
            old,
            new,
        }
    }

    /// (P6-GL2-3, SEC-199) The push card: one line per command in order, a moved tag said so,
    /// the fixed line last; an unreadable list says so; the probe changes nothing; more refs
    /// than a card lists are refused (never cut), an unreadable list is not counted.
    #[test]
    fn a_push_card_lists_every_ref_and_the_fixed_line() {
        let list = PushUpdates::Read {
            commands: vec![
                rc(RefKind::Create, "refs/heads/new"),
                rc(RefKind::Update, "refs/heads/main"),
                rc(RefKind::Delete, "refs/heads/old"),
                rc(RefKind::Create, "refs/tags/v1"),
                rc(RefKind::Update, "refs/tags/v1"),
            ],
        };
        let (s, un) = push_card(Some(&list));
        assert!(un.is_none());
        assert_eq!(
            val(&s, "Branches and tags").unwrap(),
            "created refs/heads/new\nupdated refs/heads/main\ndeleted refs/heads/old\n\
             created refs/tags/v1\nmoved refs/tags/v1 to another commit\n\
             A forced update looks like any update; no file is shown."
        );
        assert!(val(&s, "Repository").is_some());
        let (s, _) = push_card(Some(&PushUpdates::Unreadable));
        assert_eq!(
            val(&s, "Branches and tags").unwrap(),
            "The branches and tags this push changes could not be read.\n\
             A forced update looks like any update; no file is shown."
        );
        let (s, _) = push_card(Some(&PushUpdates::Read { commands: vec![] }));
        assert!(
            val(&s, "Branches and tags")
                .unwrap()
                .starts_with("No branch or tag is changed.\n")
        );
        let max = aurora_core::limits::CARD_PUSH_REFS_MAX as usize;
        let many = |n: usize| PushUpdates::Read {
            commands: (0..n)
                .map(|i| rc(RefKind::Create, &format!("refs/heads/b{i}")))
                .collect(),
        };
        let (s, un) = push_card(Some(&many(max)));
        assert!(un.is_none(), "{un:?}");
        assert_eq!(
            val(&s, "Branches and tags").unwrap().lines().count(),
            max + 1
        );
        assert_eq!(
            push_card(Some(&many(max + 1))).1,
            Some(Unshown::TooManyRefs(max + 1))
        );
        assert_eq!(push_card(Some(&PushUpdates::Unreadable)).1, None);
    }

    #[test]
    fn sanitized_and_clamped() {
        let s = run(
            json!({"title":"T\nx","fields":[{"label":"A\u{202e}","source":"query","name":"v"}]}),
            "/",
            Some(&format!("v={}", "z".repeat(500))),
            b"",
            false,
        );
        assert!(!s.title.contains('\n'));
        assert!(s.fields[0].value.chars().count() <= 200);
        assert!(!s.fields[0].label.contains('\u{202e}'));
    }

    /// (FIX-331, D-555) A `whole` value is a line when it fits one, a block when it has line
    /// breaks or is longer, never cut; one that cannot be shown is reported, a body that cannot
    /// be read only where the entry requires its card.
    #[test]
    fn a_whole_value_is_shown_whole_or_reported() {
        let entry = |required: bool| -> Approval {
            serde_json::from_value(json!({"title":"T","lookup_required":required,"fields":[
                {"label":"Message","source":"body","steps":[{"json":"/m"}],"whole":true}]}))
            .unwrap()
        };
        let look = |required: bool, body: &[u8], truncated: bool| {
            let a = entry(required);
            let hdr = |_: &str| None;
            let inp = Input {
                method: "POST",
                host: "api.example.com",
                base_path: None,
                path: "/x",
                query: None,
                header: &hdr,
                body_prefix: body,
                truncated,
                declared_hosts: &[],
                web_hosts: &[],
                injected_headers: &[],
                raw_path: "/x",
                lookups: no_lookups(),
                hints: no_hints(),
                push: None,
            };
            (summarize(&a, &inp), unshown(&a, &inp))
        };
        let body = |m: &str| json!({ "m": m }).to_string().into_bytes();
        let (s, why) = look(true, &body("short"), false);
        assert!(s.fields[0].block.is_none() && why.is_none(), "{s:?}");
        for m in ["one\n\n  two", &"w".repeat(900)] {
            let (s, why) = look(true, &body(m), false);
            assert_eq!(s.fields[0].value, m);
            assert!(s.fields[0].block.is_some() && why.is_none(), "{s:?}");
        }
        for required in [true, false] {
            let (s, why) = look(required, &body(&"x\n".repeat(201)), false);
            assert_eq!(
                val(&s, "Message").as_deref(),
                Some("not verified: too large")
            );
            assert_eq!(why, Some(Unshown::TooLong("Message".into())));
            for (b, truncated) in [
                (body("cut off"), true),
                (br#"{"m":"a","m":"b"}"#.to_vec(), false),
                (b"not json".to_vec(), false),
            ] {
                let (s, why) = look(required, &b, truncated);
                assert!(val(&s, "Message").is_none(), "{s:?}");
                // (FIX-331 review) On every entry, not only where lookups are required.
                assert_eq!(why, Some(Unshown::Unread("Message".into())), "{required}");
            }
        }
        // No message at all: nothing to show.
        assert_eq!(look(true, b"{}", false).1, None);
        assert_eq!(look(false, b"{}", false).1, None);
        assert!(reads_whole_body(&entry(false)));
    }

    /// (FIX-331 review) A form body is not JSON: its form value is the one shown, and the
    /// request may be asked about. A body neither value reads is refused; one with the form
    /// value given twice too.
    #[test]
    fn a_whole_value_from_a_form_or_from_neither() {
        let a: Approval = serde_json::from_value(json!({"title":"T","fields":[
            {"label":"Message","source":"body","steps":[{"json":"/m"}],"whole":true},
            {"label":"Message (form)","source":"body","steps":[{"form":"m"}],"whole":true}]}))
        .unwrap();
        let look = |ct: &'static str, body: &[u8]| {
            let hdr = move |n: &str| {
                n.eq_ignore_ascii_case("content-type")
                    .then(|| ct.to_owned())
            };
            let inp = Input {
                method: "POST",
                host: "api.example.com",
                base_path: None,
                path: "/x",
                query: None,
                header: &hdr,
                body_prefix: body,
                truncated: false,
                declared_hosts: &[],
                web_hosts: &[],
                injected_headers: &[],
                raw_path: "/x",
                lookups: no_lookups(),
                hints: no_hints(),
                push: None,
            };
            (summarize(&a, &inp), unshown(&a, &inp))
        };
        let form = "application/x-www-form-urlencoded";
        let (s, why) = look(form, b"m=Form+message");
        assert_eq!(val(&s, "Message (form)").as_deref(), Some("Form message"));
        assert_eq!(why, None);
        let (_, why) = look("application/json", b"m=Form+message");
        assert_eq!(why, Some(Unshown::Unread("Message".into())));
        let (_, why) = look(form, b"m=a&m=b");
        assert!(matches!(why, Some(Unshown::Unread(_))), "{why:?}");
        // A form that has no message has none: nothing is left unshown.
        assert_eq!(look(form, b"other=1").1, None);
        assert_eq!(look("application/json", br#"{"other":1}"#).1, None);
    }

    /// (FIX-331 review) A `whole` row past the rows a card keeps is reported, not dropped.
    #[test]
    fn a_whole_value_past_the_last_row_is_reported() {
        let mut fields: Vec<serde_json::Value> = (0..aurora_core::limits::SUMMARY_FIELDS_MAX)
            .map(|i| json!({"label": format!("P{i}"), "source":"path","segment":1}))
            .collect();
        fields
            .push(json!({"label":"Message","source":"body","steps":[{"json":"/m"}],"whole":true}));
        let a: Approval = serde_json::from_value(json!({"title":"T","fields":fields})).unwrap();
        let hdr = |_: &str| None;
        let inp = Input {
            method: "POST",
            host: "api.example.com",
            base_path: None,
            path: "/x",
            query: None,
            header: &hdr,
            body_prefix: br#"{"m":"hello"}"#,
            truncated: false,
            declared_hosts: &[],
            web_hosts: &[],
            injected_headers: &[],
            raw_path: "/x",
            lookups: no_lookups(),
            hints: no_hints(),
            push: None,
        };
        assert_eq!(unshown(&a, &inp), Some(Unshown::TooLong("Message".into())));
        assert!(val(&summarize(&a, &inp), "Message").is_none());
    }

    // (FIX-374) The `members` decoder: the members of an object but the ones another row shows.
    fn members_card(except: &[&str]) -> Approval {
        serde_json::from_value(json!({"title":"T","fields":[
            {"label":"Summary","source":"body","steps":[{"json":"/fields/summary"}]},
            {"label":"Other fields","source":"body","whole":true,
             "steps":[{"members":{"at":"/fields","except":except}}]}]}))
        .unwrap()
    }

    fn members_ask(a: &Approval, body: &serde_json::Value) -> (ApprovalSummary, Option<Unshown>) {
        let body = serde_json::to_vec(body).unwrap();
        let hdr = |_: &str| None;
        let inp = Input {
            method: "POST",
            host: "api.example.com",
            base_path: None,
            path: "/x",
            query: None,
            header: &hdr,
            body_prefix: &body,
            truncated: false,
            declared_hosts: &[],
            web_hosts: &[],
            injected_headers: &[],
            raw_path: "/x",
            lookups: no_lookups(),
            hints: no_hints(),
            push: None,
        };
        (summarize(a, &inp), unshown(a, &inp))
    }

    fn other(s: &ApprovalSummary) -> Option<String> {
        val(s, "Other fields")
    }

    #[test]
    fn members_keeps_the_order_sent_and_honours_except() {
        let a = members_card(&["summary"]);
        let (s, why) = members_ask(
            &a,
            &json!({"fields": {"zeta": 1, "summary": "S", "alpha": "a", "mid": true}}),
        );
        assert_eq!(why, None);
        assert_eq!(val(&s, "Summary").as_deref(), Some("S"));
        let o = other(&s).unwrap();
        let lines: Vec<&str> = o.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        assert_eq!(
            lines,
            [r#""zeta" = 1"#, r#""alpha" = "a""#, r#""mid" = true"#],
            "{o}"
        );
    }

    #[test]
    fn members_shows_a_case_variant_of_an_excepted_name() {
        // With no row of its own, a name is shown in any spelling but the exact one.
        let a: Approval = serde_json::from_value(json!({"title":"T","fields":[
            {"label":"Other fields","source":"body","whole":true,
             "steps":[{"members":{"at":"/fields","except":["summary"]}}]}]}))
        .unwrap();
        let (s, why) = members_ask(&a, &json!({"fields": {"Summary": "X", "summary": "S"}}));
        assert_eq!(why, None);
        assert_eq!(other(&s).as_deref(), Some(r#""Summary" = "X""#));
        // Next to a row that reads `summary`, both spellings sent have two readings: refused.
        let a = members_card(&["summary"]);
        let (s, why) = members_ask(&a, &json!({"fields": {"Summary": "X", "summary": "S"}}));
        assert!(why.is_some(), "{s:?}");
    }

    #[test]
    fn members_writes_each_kind_of_value_as_compact_json() {
        let a = members_card(&["summary"]);
        let (s, why) = members_ask(
            &a,
            &json!({"fields": {"s": "1", "n": 1, "z": null, "o": {"b": 1, "a": [1, "x"]}, "l": [], "f": 1.5}}),
        );
        assert_eq!(why, None);
        let o = other(&s).unwrap();
        for line in [
            r#""s" = "1""#,
            r#""n" = 1"#,
            r#""z" = null"#,
            r#""o" = {"b":1,"a":[1,"x"]}"#,
            r#""l" = []"#,
            r#""f" = 1.5"#,
        ] {
            assert!(o.lines().any(|l| l.trim() == line), "{line} in {o}");
        }
    }

    #[test]
    fn members_names_and_values_cannot_pass_for_another_line() {
        let a = members_card(&["summary"]);
        let hostile = "a\"\n\"b\" = \"2\\ \u{202E}\u{200B}\r\t\u{85}\u{2028}\u{1b}";
        let (s, why) = members_ask(
            &a,
            &json!({"fields": {hostile: "x", "v": hostile, "w": {hostile: [hostile]}}}),
        );
        assert_eq!(why, None, "{s:?}");
        let o = other(&s).unwrap();
        // Three members, so three lines that start a member: nothing the sender wrote made a
        // fourth, and no invisible character is on the card as it is.
        let starts = o
            .lines()
            .filter(|l| l.trim_start().starts_with('"'))
            .count();
        assert_eq!(starts, 3, "{o}");
        for bad in [
            '\u{202E}', '\u{200B}', '\u{85}', '\u{2028}', '\u{1b}', '\r', '\t',
        ] {
            assert!(!o.contains(bad), "{bad:?} raw in {o:?}");
        }
        assert!(o.contains(r#"\"b\" = \"2"#), "{o}");
    }

    #[test]
    fn members_an_excepted_member_that_is_null_or_empty_stays_on_the_card() {
        let a = members_card(&["summary"]);
        let (s, why) = members_ask(&a, &json!({"fields": {"summary": null, "a": 1}}));
        assert_eq!(why, None);
        let o = other(&s).unwrap();
        assert_eq!(
            o.lines().map(str::trim).collect::<Vec<_>>(),
            [r#""summary" = null"#, r#""a" = 1"#]
        );
        for cleared in [json!(null), json!("")] {
            let (s, why) = members_ask(&a, &json!({"fields": {"summary": cleared}}));
            assert_eq!(why, None);
            assert_eq!(other(&s), Some(format!("\"summary\" = {cleared}")));
        }
        // A value a row shows is not repeated.
        let (s, _) = members_ask(&a, &json!({"fields": {"summary": "S"}}));
        assert_eq!(other(&s), None);
    }

    #[test]
    fn members_with_nothing_to_show_shows_nothing() {
        let a = members_card(&["summary"]);
        for body in [
            json!({"fields": {"summary": "S"}}),
            json!({"fields": {}}),
            json!({"fields": null}),
            json!({"other": 1}),
        ] {
            let (s, why) = members_ask(&a, &body);
            assert_eq!(why, None, "{body}");
            assert_eq!(other(&s), None, "{body}");
        }
    }

    #[test]
    fn members_that_cannot_be_shown_whole_refuse_the_request() {
        let a = members_card(&["summary"]);
        for body in [
            json!({"fields": []}),
            json!({"fields": "x"}),
            json!({"fields": 3}),
            json!({"fields": true}),
        ] {
            let (_, why) = members_ask(&a, &body);
            assert_eq!(why, Some(Unshown::Unread("Other fields".into())), "{body}");
        }
        // A name sent twice has two readings, an excepted one too, and one deeper down.
        for raw in [
            r#"{"fields":{"a":1,"a":2}}"#,
            r#"{"fields":{"summary":"x","summary":"y","a":1}}"#,
            r#"{"fields":{"a":{"b":1,"b":2}}}"#,
        ] {
            let hdr = |_: &str| None;
            let inp = Input {
                method: "POST",
                host: "api.example.com",
                base_path: None,
                path: "/x",
                query: None,
                header: &hdr,
                body_prefix: raw.as_bytes(),
                truncated: false,
                declared_hosts: &[],
                web_hosts: &[],
                injected_headers: &[],
                raw_path: "/x",
                lookups: no_lookups(),
                hints: no_hints(),
                push: None,
            };
            assert_eq!(
                unshown(&a, &inp),
                Some(Unshown::Unread("Other fields".into())),
                "{raw}"
            );
        }
        // A body read only in part.
        let big = serde_json::to_vec(&json!({"fields": {"a": 1}})).unwrap();
        let hdr = |_: &str| None;
        let inp = Input {
            method: "POST",
            host: "api.example.com",
            base_path: None,
            path: "/x",
            query: None,
            header: &hdr,
            body_prefix: &big,
            truncated: true,
            declared_hosts: &[],
            web_hosts: &[],
            injected_headers: &[],
            raw_path: "/x",
            lookups: no_lookups(),
            hints: no_hints(),
            push: None,
        };
        assert_eq!(
            unshown(&a, &inp),
            Some(Unshown::Unread("Other fields".into()))
        );
    }

    #[test]
    fn members_too_long_for_the_card_refuse_the_request() {
        let a = members_card(&["summary"]);
        let huge = "x".repeat(40_000);
        let (s, why) = members_ask(&a, &json!({"fields": {"customfield_10010": huge}}));
        assert_eq!(why, Some(Unshown::TooLong("Other fields".into())));
        assert!(!other(&s).unwrap_or_default().contains("xxxx"));
        let many: serde_json::Map<String, serde_json::Value> = (0..400)
            .map(|i| (format!("customfield_{i}"), json!("v")))
            .collect();
        let (_, why) = members_ask(&a, &json!({"fields": many}));
        assert_eq!(why, Some(Unshown::TooLong("Other fields".into())));
        // One that fits, long as it is, is shown whole.
        let fits = "y".repeat(600);
        let (s, why) = members_ask(&a, &json!({"fields": {"a": fits}}));
        assert_eq!(why, None);
        assert!(other(&s).unwrap().contains(&fits));
    }
}
