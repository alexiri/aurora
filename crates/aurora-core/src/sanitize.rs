//! Sanitizers for untrusted text (`02 §Untrusted text`). The only sanitizers
//! to use before placing model/user/plugin/connector text in platform voice.
//!
//! Handling: C0/C1 controls, DEL, bidi controls and Unicode `Cf` format
//! characters (zero-width etc.) are removed. Whitespace (including `\t`,
//! `\r`, U+0085, Unicode spaces) collapses to a single space; `\n` is kept
//! by [`block`] only.

mod chunk;
mod safe;
pub use chunk::markdown_chunks;
pub use safe::{
    allowed_link_scheme, anchor_is_closed, break_preview_urls, broadcast_here, defang_prose,
    escape_table_excess, has_preview_url, link_host_lie, markdown_fallbacks, markdown_safe,
};

/// `true` for characters that are removed outright: controls (C0, DEL, C1)
/// that are not whitespace, plus Unicode general category `Cf`
/// (includes bidi controls U+202A-202E, U+2066-2069, U+200E/F, U+061C).
pub fn is_stripped(c: char) -> bool {
    (c.is_control() && !c.is_whitespace()) || is_format(c)
}

/// Unicode `Cf` (Format) code points (Unicode 15/16 table).
fn is_format(c: char) -> bool {
    matches!(u32::from(c),
        0x00AD
        | 0x0600..=0x0605
        | 0x061C
        | 0x06DD
        | 0x070F
        | 0x0890..=0x0891
        | 0x08E2
        | 0x180E
        | 0x200B..=0x200F
        | 0x202A..=0x202E
        | 0x2060..=0x2064
        | 0x2066..=0x206F
        | 0xFEFF
        | 0xFFF9..=0xFFFB
        | 0x110BD
        | 0x110CD
        | 0x13430..=0x1343F
        | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A
        | 0xE0001
        | 0xE0020..=0xE007F)
}

fn is_newline(c: char) -> bool {
    matches!(c, '\n' | '\u{2028}' | '\u{2029}')
}

fn normalize(s: &str, keep_newlines: bool) -> String {
    let mut out = String::with_capacity(s.len().min(4096));
    let mut newlines = 0usize;
    let mut space = false;
    for c in s.chars() {
        if is_newline(c) {
            if keep_newlines {
                newlines += 1;
            } else {
                space = true;
            }
        } else if c.is_whitespace() {
            space = true;
        } else if is_stripped(c) {
            continue;
        } else {
            if !out.is_empty() {
                if newlines > 0 {
                    for _ in 0..newlines.min(2) {
                        out.push('\n');
                    }
                } else if space {
                    out.push(' ');
                }
            }
            newlines = 0;
            space = false;
            out.push(c);
        }
    }
    out
}

/// Clamp to at most `max` chars; if cut, the last char is `…`.
fn clamp(mut s: String, max: usize) -> String {
    if s.chars().count() <= max {
        return s;
    }
    if max == 0 {
        return String::new();
    }
    let cut = s.char_indices().nth(max - 1).map_or(s.len(), |(i, _)| i);
    s.truncate(cut);
    s.truncate(s.trim_end().len());
    s.push('…');
    s
}

/// Single line: no newlines, collapsed whitespace, trimmed, <= `max` chars.
pub fn one_line(s: &str, max: usize) -> String {
    clamp(normalize(s, false), max)
}

/// (FIX-025, D-158) A start-failure reason or substrate event shown to users and operators:
/// [`one_line`], with credentials masked: URL userinfo (`scheme://user:pass@` → `scheme://***@`),
/// Aurora tokens (`aub_…` → `aub_***`), `Bearer`/`Basic` credentials, and the values of
/// `password=`, `token=`, `secret=`, `key=` style pairs. Defence in depth: the sources (Kubernetes
/// events, scheduler and registry messages, supervisor errors) do not carry secrets by design.
pub fn reason(s: &str, max: usize) -> String {
    let (line, cut) = whole_words(s, max.saturating_mul(2).max(64));
    let mut masker = Masker::default();
    let mut out: Vec<String> = Vec::new();
    for word in line.split(' ') {
        masker.word(word, &mut out);
    }
    let mut masked = out.join(" ");
    if cut {
        masked.push('…');
    }
    clamp(masked, max)
}

/// (D-605) [`reason`]'s credential masking over a body that keeps its lines and spacing: a tool
/// input or output, a subagent's text, thinking. It also masks private-key blocks, and removes
/// ANSI escape sequences and stripped characters. Nothing is clamped; [`cut_body`] does that,
/// **after** this, so a cut cannot halve a credential out of recognition.
pub fn body(s: &str) -> String {
    let plain = strip_ansi(s);
    let blocked = mask_private_keys(&plain);
    let mut out = String::with_capacity(blocked.len());
    let mut masker = Masker {
        body: true,
        ..Masker::default()
    };
    let mut words: Vec<String> = Vec::new();
    // The next closing `"` and `'` (of each level) at or after the last line that left one open;
    // looked up only forwards, so that all the lines together are searched once.
    let mut next_quote: [[Option<usize>; LEVELS]; 2] = [[None; LEVELS]; 2];
    let mut line_at = 0;
    for (i, line) in blocked.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let line_end = line_at + line.len();
        line_at = line_end + 1;
        let mut rest = line;
        while !rest.is_empty() {
            let word_at = rest
                .find(|c: char| !c.is_whitespace())
                .unwrap_or(rest.len());
            let (space, tail) = rest.split_at(word_at);
            let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
            let (word, next) = tail.split_at(end);
            rest = next;
            if word.is_empty() {
                out.push_str(space);
                continue;
            }
            words.clear();
            masker.word(word, &mut words);
            if let Some(w) = words.first() {
                out.push_str(space);
                out.push_str(w);
            }
        }
        // A quote left open by a masked value goes on to the line that closes it; one that is
        // never closed ends with its line. The command families end with the line unless it
        // continues.
        if let Some(q) = masker.quoted {
            let next = &mut next_quote[usize::from(q == '\'')][masker.quote_level];
            if next.is_none_or(|at| at < line_end) {
                *next = Some(
                    closing_quote(&blocked[line_end..], q, masker.quote_level)
                        .map_or(usize::MAX, |at| line_end + at),
                );
            }
            if *next == Some(usize::MAX) {
                masker.quoted = None;
                masker.quote_level = 0;
            }
        }
        if !line.trim_end().ends_with('\\') {
            masker.family = Families::default();
        }
    }
    out
}

/// How much of a text [`body_head`] reads.
const HEAD_MAX: usize = 64 * 1024;

/// [`body`] over the head of a text that is then cut to a short line.
pub fn body_head(s: &str) -> String {
    body_head_within(s, HEAD_MAX)
}

/// [`body`] over at most `max` bytes of `s`. A longer text is read up to the end of a word, so
/// that the reading itself leaves no half credential behind; one with no word ending in reach is
/// only `…`.
pub fn body_head_within(s: &str, max: usize) -> String {
    if s.len() <= max {
        return body(s);
    }
    let head = &s[..s.floor_char_boundary(max)];
    let words = &head[..head.rfind(char::is_whitespace).unwrap_or(0)];
    if words.trim().is_empty() {
        return "…".to_owned();
    }
    body(words)
}

/// `s` without ANSI escape sequences and without [`is_stripped`] characters (newlines, tabs and
/// carriage returns stay).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                // CSI: up to the final byte.
                Some('[') => {
                    for d in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&d) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ESC \.
                Some(']') => {
                    while let Some(d) = chars.next() {
                        if d == '\u{7}' {
                            break;
                        }
                        if d == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if c == '\n' || c == '\t' || c == '\r' || !is_stripped(c) {
            out.push(c);
        }
    }
    out
}

/// Private-key blocks (`-----BEGIN … PRIVATE KEY-----` to `-----END … -----`) become `***`
/// between their markers. A block with no end is masked to the end of the text, one with no
/// beginning (the text was cut there) from its start.
fn mask_private_keys(s: &str) -> std::borrow::Cow<'_, str> {
    const MARK: &str = "PRIVATE KEY";
    if !s.contains(MARK) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut from = 0;
    // Each marker is looked for again only once the text has passed the one found.
    let mut begin = key_marker(s, "-----BEGIN ", 0);
    let mut end = key_marker(s, "-----END ", 0);
    loop {
        if begin.is_some_and(|(b0, _)| b0 < from) {
            begin = key_marker(s, "-----BEGIN ", from);
        }
        if end.is_some_and(|(e0, _)| e0 < from) {
            end = key_marker(s, "-----END ", from);
        }
        match (begin, end) {
            (Some((b0, b1)), end) if end.is_none_or(|(e0, _)| e0 > b0) => {
                out.push_str(&s[from..b1]);
                out.push_str("***");
                match end {
                    Some((e0, e1)) => {
                        out.push_str(&s[e0..e1]);
                        from = e1;
                    }
                    None => return std::borrow::Cow::Owned(out),
                }
            }
            (_, Some((e0, e1))) => {
                out.push_str("***");
                out.push_str(&s[e0..e1]);
                from = e1;
            }
            _ => {
                out.push_str(&s[from..]);
                return std::borrow::Cow::Owned(out);
            }
        }
    }
}

/// The byte range of the first `prefix … PRIVATE KEY-----` marker in `s` at or after `from`.
fn key_marker(s: &str, prefix: &str, from: usize) -> Option<(usize, usize)> {
    let mut at = from;
    while let Some(i) = s[at..].find(prefix).map(|i| at + i) {
        let after = i + prefix.len();
        let close = s[after..].find("-----").map(|j| after + j);
        if let Some(j) = close
            && j - after <= 64
            && s[after..j].contains("PRIVATE KEY")
        {
            return Some((i, j + 5));
        }
        at = after;
    }
    None
}

/// The bytes `s` takes as a JSON string, quotes included.
pub fn json_len(s: &str) -> usize {
    2 + s.chars().map(json_char_len).sum::<usize>()
}

fn json_char_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if u32::from(c) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

/// Where the middle of a cut body was.
const CUT_MARK: &str = "\n[…]\n";

/// (D-605) `s` unchanged when it takes at most `max` bytes as a JSON string; else its start and
/// its end, three to one, with a marker between, and the number of bytes left out.
pub fn cut_body(s: String, max: usize) -> (String, u64) {
    if json_len(&s) <= max {
        return (s, 0);
    }
    let room = max.saturating_sub(json_len(CUT_MARK));
    let mut head_room = room / 4 * 3;
    let mut head_end = 0;
    for (i, c) in s.char_indices() {
        let n = json_char_len(c);
        if n > head_room {
            break;
        }
        head_room -= n;
        head_end = i + c.len_utf8();
    }
    let mut tail_room = room - room / 4 * 3;
    let mut tail_start = s.len();
    for (i, c) in s.char_indices().rev() {
        let n = json_char_len(c);
        if n > tail_room || i < head_end {
            break;
        }
        tail_room -= n;
        tail_start = i;
    }
    let cut = (tail_start - head_end) as u64;
    let out = format!("{}{CUT_MARK}{}", &s[..head_end], &s[tail_start..]);
    (out, cut)
}

/// The state of credential masking across the words of a text.
#[derive(Default)]
struct Masker {
    family: Families,
    pending: Pending,
    /// A masked value that opened a quote: the words up to the closing one belong to it.
    quoted: Option<char>,
    /// The backslashes in front of that quote (JSON inside a string), at most [`LEVELS`] - 1.
    quote_level: usize,
    /// Masking a [`body`], where the names of [`NOT_SECRET`] are shown.
    body: bool,
}

/// JSON nested in strings is followed this deep.
const LEVELS: usize = 4;

/// Where `q` first closes a value opened behind `level` backslashes: in JSON, also JSON inside a
/// string, an escaped quote does not close. A single quote has no escapes.
fn closing_quote(s: &str, q: char, level: usize) -> Option<usize> {
    s.match_indices(q).map(|(i, _)| i).find(|&i| {
        if q != '"' {
            return true;
        }
        let escapes = s.as_bytes()[..i]
            .iter()
            .rev()
            .take_while(|b| **b == b'\\')
            .count();
        escapes % (2 * (level + 1)) == level
    })
}

/// Names that end like a secret's and name a thing: a tracker's issue, a database column. Only
/// bodies show their values.
const NOT_SECRET: [&str; 11] = [
    "issue_key",
    "project_key",
    "parent_key",
    "epic_key",
    "space_key",
    "inward_issue_key",
    "outward_issue_key",
    "sort_key",
    "primary_key",
    "foreign_key",
    "partition_key",
];

/// Names a JSON field has for a credential, written without a separator.
const SECRET_FIELD_ENDINGS: [&str; 7] = [
    "apikey",
    "secretkey",
    "privatekey",
    "accesskey",
    "clientsecret",
    "accesstoken",
    "refreshtoken",
];

/// Prefixes of credentials that stand alone, and the fewest key characters behind one.
const TOKEN_PREFIXES: [(&str, usize); 16] = [
    // A provider's secret key, as AI providers issue them.
    ("sk-", 8),
    ("ghp_", 16),
    ("gho_", 16),
    ("ghu_", 16),
    ("ghs_", 16),
    ("ghr_", 16),
    ("github_pat_", 20),
    ("glpat-", 16),
    ("xoxa-", 8),
    ("xoxb-", 8),
    ("xoxe-", 8),
    ("xoxp-", 8),
    ("xoxr-", 8),
    ("xoxs-", 8),
    ("xapp-", 8),
    ("eyJ", 0),
];

const SECRET_KEYS: [&str; 8] = [
    "password",
    "passwd",
    "token",
    "secret",
    "apikey",
    "api_key",
    "key",
    "authorization",
];
// (FIX-253 review) Long flags whose value is a credential, and the short flags read in their
// command family only (`mysql -p…`, `curl -u …`): the bare `-p` of `ls -p` is not a password.
const SECRET_FLAGS: [&str; 7] = [
    "--token",
    "--password",
    "--passwd",
    "--secret",
    "--api-key",
    "--apikey",
    "--passphrase",
];
// (FIX-265) Environment names end in the secret word with or without a separator
// (`PGPASSWORD`, `MYSQL_PWD`, `GHTOKEN`); read for the `=` form only.
const ENV_ENDINGS: [&str; 7] = [
    "password", "passwd", "pwd", "token", "secret", "key", "sshpass",
];
// The words that name a scheme behind `Authorization:`; the credential follows them.
const SCHEMES: [&str; 7] = [
    "bearer",
    "basic",
    "token",
    "apikey",
    "digest",
    "bot",
    "negotiate",
];

fn secret_name(k: &str, keys: &[&str; 8]) -> bool {
    keys.iter()
        .any(|s| k == *s || k.ends_with(&format!("_{s}")) || k.ends_with(&format!("-{s}")))
}

impl Masker {
    /// Whether `name` (in lower case) names a credential.
    fn secret(&self, name: &str) -> bool {
        !self.harmless(name) && secret_name(name, &SECRET_KEYS)
    }

    fn harmless(&self, name: &str) -> bool {
        self.body && NOT_SECRET.contains(&name.trim_start_matches('-').replace('-', "_").as_str())
    }

    /// An environment name or a long flag's: it ends in the secret word.
    fn secret_env(&self, name: &str) -> bool {
        !self.harmless(name)
            && (ENV_ENDINGS.iter().any(|e| name.ends_with(e)) || name == "passphrase")
    }

    /// A JSON field's name. A bare `"key":` is far more often an issue or map key than a
    /// credential.
    fn secret_field(&self, name: &str) -> bool {
        name != "key"
            && (self.secret(name)
                || name == "cookie"
                || SECRET_FIELD_ENDINGS.iter().any(|e| name.ends_with(e)))
    }

    /// Every `"name":value` of a word, as compact JSON has them.
    fn mask_json_pairs(&mut self, w: String) -> String {
        let mut out = String::new();
        let mut copied = 0;
        for (colon, _) in w.match_indices(':') {
            if colon < copied {
                continue;
            }
            // (Quoted, also as JSON inside a string: `\"name\":`.)
            let before = w[..colon].trim_end_matches(['"', '\'', '\\']);
            if before.len() == colon {
                continue;
            }
            let start = before.len()
                - before
                    .bytes()
                    .rev()
                    .take_while(|b| is_key_char(char::from(*b)))
                    .count();
            if !w[..start].ends_with(['"', '\''])
                || !self.secret_field(&before[start..].to_ascii_lowercase())
            {
                continue;
            }
            let value = &w[colon + 1..];
            let open = value.len() - value.trim_start_matches('\\').len();
            let value = &value[open..];
            let (at, len) = match value.chars().next() {
                None => {
                    self.pending = Pending::Header;
                    continue;
                }
                Some('{' | '[') => continue,
                // Masked already: looking for where it ends would search the rest each time.
                Some('*') if value.starts_with("***") => continue,
                Some(q @ ('"' | '\'')) => {
                    let inner = &value[1..];
                    let len = if let Some(close) = closing_quote(inner, q, open) {
                        match q {
                            // Its own backslashes belong to the closing quote.
                            '"' => close - open,
                            _ => inner[..close].trim_end_matches('\\').len(),
                        }
                    } else {
                        if self.quoted.is_none() {
                            self.quoted = Some(q);
                            self.quote_level = open.min(LEVELS - 1);
                        }
                        inner.len()
                    };
                    (colon + 1 + open + 1, len)
                }
                Some(_) => {
                    let len = value.find([',', '}', ']']).unwrap_or(value.len());
                    (colon + 1 + open, len)
                }
            };
            if len == 0 || w[at..].starts_with("***") {
                continue;
            }
            out.push_str(&w[copied..at]);
            out.push_str("***");
            copied = at + len;
        }
        if copied == 0 {
            return w;
        }
        out.push_str(&w[copied..]);
        out
    }

    /// Every `name=value` pair of a word whose name is a secret's (a query string).
    fn mask_later_pairs(&mut self, w: String) -> String {
        let mut out = String::new();
        let mut copied = 0;
        // The next `&` that begins another pair, found once and reused.
        let mut next_pair: Option<usize> = None;
        for (i, _) in w.match_indices('=') {
            if i < copied {
                continue;
            }
            let name_at = i - w[..i]
                .bytes()
                .rev()
                .take_while(|b| is_key_char(char::from(*b)))
                .count();
            let k = w[name_at..i].trim_start_matches('-').to_ascii_lowercase();
            if !self.secret(&k) && !self.secret_env(&k) {
                continue;
            }
            // The value ends where the next pair begins; an `&` of its own belongs to it.
            if next_pair.is_none_or(|at| at <= i) {
                next_pair = Some(
                    w[i + 1..]
                        .match_indices('&')
                        .map(|(j, _)| i + 1 + j)
                        .find(|&j| w[j + 1..].trim_start_matches(is_key_char).starts_with('='))
                        .unwrap_or(w.len()),
                );
            }
            let end = next_pair.unwrap_or(w.len());
            if end > i + 1 && !w[i + 1..].starts_with("***") {
                self.quoted = self.quoted.or_else(|| open_quote(&w[i + 1..end]));
                out.push_str(&w[copied..=i]);
                out.push_str("***");
                copied = end;
            }
        }
        if copied == 0 {
            return w;
        }
        out.push_str(&w[copied..]);
        out
    }

    /// Pushes what `word` shows as: nothing when it belongs to a masked quoted value.
    fn word(&mut self, word: &str, out: &mut Vec<String>) {
        if let Some(q) = self.quoted {
            if closing_quote(word, q, self.quote_level).is_some() {
                self.quoted = None;
                self.quote_level = 0;
            }
            return;
        }
        let lower = word.to_ascii_lowercase();
        self.family.note(&lower);
        match self.pending {
            Pending::Header => {
                // `Authorization: Basic x`: the scheme word is shown, its credential masked.
                if SCHEMES.contains(&lower.as_str()) || lower == "bearer:" {
                    out.push(word.to_owned());
                    return;
                }
                self.pending = Pending::Nothing;
                self.quoted = open_quote(word);
                out.push("***".into());
                return;
            }
            Pending::Value => {
                // A scheme word as a flag's value is masked too, and so is what follows it.
                if lower != "bearer" && lower != "basic" {
                    self.pending = Pending::Nothing;
                }
                self.quoted = open_quote(word);
                out.push("***".into());
                return;
            }
            Pending::Nothing => {}
        }
        // A word that **is** an `Authorization:` or `Proxy-Authorization:` header (`-H…`,
        // `--header=…`, quoted or not). With a scheme or nothing behind the name, it holds no
        // credential and the following word does; anything else glued to the name is one.
        if let Some(value_at) = authorization_header(word) {
            let value = &word[value_at..];
            let bare = value.trim_matches(['"', '\'']).to_ascii_lowercase();
            if bare.is_empty() || SCHEMES.contains(&bare.as_str()) {
                self.pending = Pending::Header;
                out.push(word.to_owned());
            } else {
                self.quoted = open_quote(value);
                out.push(format!("{}***", &word[..value_at]));
            }
            return;
        }
        // A word that only mentions the header (a JSON body, a URL) is masked like any other
        // word below; when it ends in the name or a scheme, the following word is masked too.
        let mentions = {
            let bare: String = lower.chars().filter(|c| !matches!(c, '"' | '\'')).collect();
            bare.rsplit_once("authorization:")
                .is_some_and(|(_, after)| after.is_empty() || SCHEMES.contains(&after))
        };
        // `Bearer:` announces a credential as `Bearer` does.
        if lower == "bearer" || lower == "basic" || lower.trim_matches(['"', '\'']) == "bearer:" {
            self.pending = Pending::Header;
            out.push(word.to_owned());
            return;
        }
        if SECRET_FLAGS.contains(&lower.as_str()) {
            self.pending = Pending::Value;
            out.push(word.to_owned());
            return;
        }
        if let Some(short) = self.family.flag(word) {
            if short.value_follows {
                self.pending = Pending::Value;
            }
            self.quoted = short.quoted;
            out.push(short.shown);
            return;
        }
        let mut w = word.to_owned();
        // URL userinfo.
        if let Some(i) = w.find("://") {
            let rest = &w[i + 3..];
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            if let Some(at) = rest[..end].rfind('@') {
                w = format!("{}***{}", &w[..i + 3], &rest[at..]);
            }
        }
        // Aurora tokens anywhere in the word.
        for p in crate::token::TokenPrefix::ALL {
            let p = p.as_str();
            if let Some(i) = w.find(p)
                && w[i + p.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                && (i == 0 || !w.as_bytes()[i - 1].is_ascii_alphanumeric())
            {
                w = format!("{}{p}***", &w[..i]);
            }
        }
        // key=value / key:value pairs (the long flags' `=` form: `--password=x`).
        for sep in ['=', ':'] {
            if let Some(i) = w.find(sep) {
                let k = w[..i]
                    .trim_start_matches(['"', '\'', '{', '(', '[', '-'])
                    .to_ascii_lowercase();
                let k = k.trim_end_matches(['"', '\'']);
                let secret = self.secret(k) || (sep == '=' && self.secret_env(k));
                if !w[i + 1..].is_empty() && secret {
                    self.quoted = self.quoted.or_else(|| open_quote(&w[i + 1..]));
                    w = format!("{}{sep}***", &w[..i]);
                }
            }
        }
        // Every later `name=value` pair of the word (a query string), and `Bearer:value`.
        let bare = w.trim_start_matches(['"', '\'']);
        if bare.len() > 7 && bare.as_bytes()[..7].eq_ignore_ascii_case(b"bearer:") {
            w.truncate(w.len() - bare.len() + 7);
            w.push_str("***");
        }
        w = self.mask_later_pairs(w);
        w = self.mask_json_pairs(w);
        // A credential standing alone (`sk-…`, `ghp_…`, a JWT). After the pairs: a name that
        // looks like one (`xapp-…-token=`) must still name its value a secret.
        w = mask_tokens(w);
        // A bare header or flag name in front of its value (`Authorization: x`, `Cookie: x`,
        // `X-Api-Key: x` — header names compound: `x-api-key` ends with `-key`).
        let name = word
            .trim_matches(|c: char| c == '\'' || c == '"')
            .to_ascii_lowercase();
        if name.ends_with(':') {
            let field = name.trim_end_matches(':');
            // A JSON field (`"password": …`) keeps its closing quote. A bare `"key":` is far
            // more often an issue or map key than a credential.
            let quoted_field = field.trim_end_matches(['"', '\'']);
            let json = quoted_field != field && quoted_field != "key";
            if self.secret(field) || field == "cookie" || (json && self.secret_field(quoted_field))
            {
                self.pending = Pending::Header;
            }
        }
        if mentions {
            self.pending = Pending::Header;
        }
        out.push(w);
    }
}

/// A character of a key, a token or a pair's name.
fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// `word` with every credential that stands alone in it masked: a known prefix not after a letter
/// or digit (a percent escape such as `%3D` is neither), followed by enough key characters
/// (`desk-…`, `task-…` are words). One pass over the word.
fn mask_tokens(word: String) -> String {
    let b = word.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    // Where a run that was no JWT ends: nothing that begins inside it is one.
    let mut no_jwt_before = 0;
    let mut i = 0;
    while i < b.len() {
        let inside_a_word = i > 0 && b[i - 1].is_ascii_alphanumeric();
        let escaped = matches!(b[..i], [.., b'%', x, y]
            if x.is_ascii_hexdigit() && y.is_ascii_hexdigit());
        if (!inside_a_word || escaped)
            && let Some((keep, end)) = token_at(b, i, &mut no_jwt_before)
        {
            out.push_str(&word[copied..keep]);
            out.push_str("***");
            copied = end;
            i = end;
            continue;
        }
        i += 1;
    }
    if copied == 0 {
        return word;
    }
    out.push_str(&word[copied..]);
    out
}

/// A credential beginning at `i`: how far it is shown, and where it ends.
fn token_at(b: &[u8], i: usize, no_jwt_before: &mut usize) -> Option<(usize, usize)> {
    let run = |from: usize| {
        from + b[from..]
            .iter()
            .take_while(|c| is_key_char(char::from(**c)))
            .count()
    };
    let rest = &b[i..];
    // An AWS access key id: exactly sixteen capitals or digits behind its prefix.
    if rest.starts_with(b"AKIA") || rest.starts_with(b"ASIA") {
        let n = rest[4..]
            .iter()
            .take(17)
            .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            .count();
        return (n == 16 && !rest.get(20).is_some_and(u8::is_ascii_alphanumeric))
            .then_some((i + 4, i + 20));
    }
    let (prefix, fewest) = TOKEN_PREFIXES
        .iter()
        .find(|(p, _)| rest.starts_with(p.as_bytes()))?;
    let start = i + prefix.len();
    if *prefix != "eyJ" {
        let end = run(start);
        return (end - start >= *fewest).then_some((start, end));
    }
    // A JWT: two parts of at least eight characters and a signature, joined by dots.
    if i < *no_jwt_before {
        return None;
    }
    let header = run(i);
    let part = |dot: usize| (b.get(dot) == Some(&b'.')).then(|| (run(dot + 1), dot + 1));
    let found = part(header)
        .filter(|(end, from)| header - i >= 8 && end - from >= 8)
        .and_then(|(end, _)| part(end))
        .map(|(end, _)| (start, end));
    if found.is_none() {
        *no_jwt_before = header;
    }
    found
}

/// `s` as one line of at most `cap` characters, ending at the end of a word: the word the cut
/// falls in is dropped, because the part of it before the cut may be a credential that only its
/// rest marks as one (`https://user:password` without the `@host`). `true` when it was cut.
fn whole_words(s: &str, cap: usize) -> (String, bool) {
    let mut line = one_line(s, usize::MAX);
    let Some((end, next)) = line.char_indices().nth(cap) else {
        return (line, false);
    };
    let end = if next == ' ' {
        end
    } else {
        line[..end].rfind(' ').unwrap_or(0)
    };
    line.truncate(end);
    (line, true)
}

/// Where the value begins in a word that is an `Authorization:` header.
fn authorization_header(word: &str) -> Option<usize> {
    let quotes = ['"', '\''];
    let mut rest = word.trim_start_matches(quotes);
    if let Some(r) = rest.strip_prefix("-H") {
        rest = r;
    } else if rest
        .get(.."--header=".len())
        .is_some_and(|p| p.eq_ignore_ascii_case("--header="))
    {
        rest = &rest["--header=".len()..];
    }
    rest = rest.trim_start_matches(quotes);
    ["authorization:", "proxy-authorization:"]
        .iter()
        .find(|name| {
            rest.get(..name.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(name))
        })
        .map(|name| word.len() - rest.len() + name.len())
}

/// What [`reason`] still has to mask in the words that follow.
#[derive(Clone, Copy, Default)]
enum Pending {
    #[default]
    Nothing,
    /// A flag's value.
    Value,
    /// The value behind a header name or a scheme word: a scheme word in front of it stays.
    Header,
}

/// The quote a masked value opened and did not close.
fn open_quote(value: &str) -> Option<char> {
    let q = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    closing_quote(&value[1..], q, 0).is_none().then_some(q)
}

/// The commands seen so far in a line whose short flags carry credentials.
#[derive(Default)]
struct Families {
    /// `-p`: the database clients (`-pSECRET`) and `sshpass`.
    p: bool,
    redis: bool,
    curl: bool,
}

/// A masked short flag: the word as shown, and what of its value is still to come.
struct ShortFlag {
    shown: String,
    value_follows: bool,
    quoted: Option<char>,
}

impl Families {
    fn note(&mut self, lower: &str) {
        let base = lower.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
        match base.rsplit('/').next().unwrap_or(base) {
            "mysql" | "mariadb" | "mysqldump" | "mysqladmin" | "mariadb-dump" | "mongo"
            | "mongosh" | "sshpass" => self.p = true,
            "redis-cli" => self.redis = true,
            "curl" => self.curl = true,
            _ => {}
        }
    }

    /// A credential flag of one of the seen commands, apart (`-u bob:pw`) or with its value
    /// attached (`-ubob:pw`, `--user=bob:pw`).
    fn flag(&self, word: &str) -> Option<ShortFlag> {
        let flag = word.trim_start_matches(['"', '\'']);
        let lead = &word[..word.len() - flag.len()];
        let apart = |shown: &str| {
            Some(ShortFlag {
                shown: shown.to_owned(),
                value_follows: true,
                quoted: None,
            })
        };
        // `at`: where the attached value begins in `flag`.
        let attached = |at: usize, value_follows: bool| {
            Some(ShortFlag {
                shown: format!("{lead}{}***", &flag[..at]),
                value_follows,
                quoted: open_quote(&flag[at..]),
            })
        };
        let lower = flag.to_ascii_lowercase();
        if (self.p && lower == "-p")
            || (self.redis && (flag == "-a" || lower == "--pass"))
            || (self.curl && (lower == "--user" || lower == "--proxy-user"))
        {
            return apart(word);
        }
        if self.redis && lower.starts_with("--pass=") {
            return attached("--pass=".len(), false);
        }
        if self.curl {
            for long in ["--user=", "--proxy-user="] {
                if lower.starts_with(long) && flag.len() > long.len() {
                    return attached(long.len(), false);
                }
            }
        }
        if flag.starts_with("--") {
            return None;
        }
        // (`-p` in lower case only: `-P3306` is a port.)
        if (self.p && flag.starts_with("-p") || self.redis && flag.starts_with("-a"))
            && flag.len() > 2
        {
            return attached(2, false);
        }
        // curl's short flags group (`-su bob:pw`, `-sSubob:pw`); `-H…` is a header.
        if self.curl && flag.starts_with('-') && !flag.starts_with("-H") {
            let letters = flag[1..]
                .find(|c: char| !c.is_ascii_alphabetic())
                .map_or(flag.len(), |i| i + 1);
            if let Some(u) = flag[..letters].find(['u', 'U']) {
                if u + 1 == flag.len() {
                    return apart(word);
                }
                // All letters ending in `u` reads both ways: mask both.
                let both = letters == flag.len() && flag.ends_with(['u', 'U']);
                return attached(u + 1, both);
            }
        }
        None
    }
}

/// Like [`one_line`] but keeps `\n` (runs of more than 2 collapse to 2).
pub fn block(s: &str, max: usize) -> String {
    clamp(normalize(s, true), max)
}

/// `one_line(s, 80)`: connection labels, secret names, plugin names.
pub fn label(s: &str) -> String {
    one_line(s, 80)
}

/// (P5-GUIDE-1, moved from the supervisor's instruction renderer) One line of untrusted text for
/// platform-voiced files: control characters become spaces, runs collapse, hard clamp to `max`
/// characters (no ellipsis).
pub fn inline(s: &str, max: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut out = String::new();
    for w in cleaned.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out.chars().take(max).collect()
}

/// (P5-GUIDE-1, moved from the supervisor) Untrusted block text inside a code fence longer than
/// any backtick run it contains; control characters other than LF and TAB are dropped.
pub fn fenced(s: &str, max: usize) -> String {
    let body: String = s
        .chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .take(max)
        .collect();
    let mut run = 0usize;
    let mut longest = 0usize;
    for c in body.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}text\n{}\n{fence}\n", body.trim_end())
}

/// Text that is only text on a chat platform: one line, at most `max` chars before escaping, with
/// no formatting, mention or link of any scheme left active. For names and other people's words
/// inside a line the platform says itself.
pub fn markdown_inert(s: &str, max: usize) -> String {
    // `@` has no Markdown escape that every platform honours: the full-width sign reads the same
    // and mentions nobody.
    let data = markdown_as_data(&one_line(s, max), max).replace('@', "\u{ff20}");
    break_preview_urls(&data).replace("://", ":\\//")
}

/// Advice an agent CLI appends to (or puts before) an error for the person at its terminal.
const TERMINAL_HINTS: [&str; 12] = [
    "Please run /login",
    "Fix external API key",
    "Fix external auth token",
    "Fix the environment variable",
    "Update or unset the environment variable",
    "Unset the environment variable to use your subscription instead",
    "Unset ANTHROPIC_API_KEY to use your claude.ai account instead",
    "Unset ANTHROPIC_API_KEY and run /login to sign in with your claude.ai account",
    "Unset the apiKeyHelper setting and run /login to sign in with your claude.ai account",
    "Run /login to sign in with your claude.ai account",
    "Sign in again with your claude.ai account",
    "Sign in again to continue",
];

/// `message` without such advice (`… · <hint>`, or `Please run /login · …`): nobody reading a
/// turn's error has that terminal.
pub fn without_terminal_hints(message: &str) -> &str {
    let message = message
        .strip_prefix("Please run /login \u{b7} ")
        .unwrap_or(message);
    TERMINAL_HINTS
        .iter()
        .find_map(|h| message.strip_suffix(h)?.strip_suffix(" \u{b7} "))
        .unwrap_or(message)
}

/// [`block`] (clamped to `max` chars *before* escaping, so the result may be
/// longer) followed by markdown/HTML escaping so a renderer shows it as text.
///
/// Approach: backslash-escape every markdown-active ASCII character
/// (`\ ` * _ [ ] ( ) < > # + - ! | ~ = { } &`, and `.` after a digit, to stop
/// ordered lists). Because `[`, `]`, `(`, `)`, `<`, `>` are escaped, no link,
/// image, autolink or raw HTML can form; a URL in the input therefore appears
/// literally, with its target visible, and is never an active link
/// (`[text](http://x)` renders as the literal text `[text](http://x)`).
pub fn markdown_as_data(s: &str, max: usize) -> String {
    let b = block(s, max);
    let mut out = String::with_capacity(b.len() + b.len() / 8);
    let mut prev = ' ';
    for c in b.chars() {
        let active = matches!(
            c,
            '\\' | '`'
                | '*'
                | '_'
                | '['
                | ']'
                | '('
                | ')'
                | '<'
                | '>'
                | '#'
                | '+'
                | '-'
                | '!'
                | '|'
                | '~'
                | '='
                | '{'
                | '}'
                | '&'
        ) || (c == '.' && prev.is_ascii_digit());
        if active {
            out.push('\\');
        }
        out.push(c);
        prev = c;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// A long text is read up to the end of a word: the URL the reading would halve is left out
    /// whole, never shown without the `@` that marks its password.
    #[test]
    fn the_head_of_a_long_text_ends_at_a_word_and_is_masked() {
        let text = format!(
            "password=abc {} https://bob:hunter2@git.example/x",
            "a ".repeat((HEAD_MAX - 30) / 2)
        );
        let head = body_head(&text);
        assert!(head.starts_with("password=*** a a"), "{}", &head[..40]);
        assert!(!head.contains("bob:"), "a half address is left");
        assert_eq!(body_head(&"x".repeat(HEAD_MAX + 1)), "…");
        assert_eq!(body_head(&format!("\n{}", "x".repeat(HEAD_MAX))), "…");
    }

    #[test]
    fn reason_masks_credentials() {
        let r = reason(
            "pull https://bob:hunter2@reg.example/aurora:1 failed: unauthorized\nBearer abc.def token=xyz aub_0123456789abcdef password: s3cr3t",
            500,
        );
        for leaked in ["hunter2", "abc.def", "xyz", "0123456789abcdef", "s3cr3t"] {
            assert!(!r.contains(leaked), "{leaked} leaked in {r}");
        }
        assert!(r.contains("https://***@reg.example/aurora:1"), "{r}");
        assert!(r.contains("aub_***"), "{r}");
        // Ordinary scheduler text is unchanged.
        let s = "0/3 nodes are available: 3 Insufficient memory.";
        assert_eq!(reason(s, 300), s);
        assert_eq!(
            reason("image: docker.io/x/y:1", 300),
            "image: docker.io/x/y:1"
        );
    }

    /// (SEC-212) A provider's key on its own, as an API error may quote it.
    #[test]
    fn reason_masks_a_bare_provider_key() {
        let r = reason(
            "Incorrect key sk-ant-api03-AbCdEf123456_x, (sk-proj-ZZZZ1111yyyy) \"sk-abcdefgh\"",
            300,
        );
        for leaked in ["AbCdEf123456", "ZZZZ1111", "abcdefgh"] {
            assert!(!r.contains(leaked), "{leaked} leaked in {r}");
        }
        assert!(r.contains("sk-***"), "{r}");
        let s = "the desk-1234567890 and task-force-members, sk-short";
        assert_eq!(reason(s, 300), s);
        assert_eq!(reason(&r, 300), r, "masking again changes nothing");
    }

    /// (SEC-212) `Bearer:`, every pair of a query string, and a key behind a percent escape.
    #[test]
    fn reason_masks_bearer_colon_later_pairs_and_escaped_keys() {
        for (line, leaked) in [
            ("auth failed, Bearer: abcdef123456 refused", "abcdef123456"),
            ("sent \"Bearer:\" abcdef123456", "abcdef123456"),
            ("Bearer:abcdef123456", "abcdef123456"),
            (
                "GET https://h.example/v1:gen?alt=sse&key=madeup123",
                "madeup123",
            ),
            ("?a=1&b=2&access_token=madeup456&c=3", "madeup456"),
            ("q=api_key%3Dsk-ant-api03-madeup789", "madeup789"),
        ] {
            let r = reason(line, 300);
            assert!(!r.contains(leaked), "{leaked} leaked in {r}");
            assert_eq!(reason(&r, 300), r, "masking again changes nothing");
        }
        assert!(reason("?alt=sse&key=madeup123&n=2", 300).contains("alt=sse&key=***&n=2"));
        // A secret value that holds `&` stays wholly masked.
        assert!(!reason("password=ab&cdef", 300).contains("cdef"));
    }

    /// (SEC-212) Names shown in a system line: nothing in them is Markdown, a mention or a link.
    #[test]
    fn markdown_inert_leaves_nothing_active() {
        let t = markdown_inert(
            "[go](https://a.example) @bob irc://x ssh://y vnc://z www.a.example `c` *d* _e_",
            300,
        );
        assert!(!t.contains("://") && !t.contains("www.a"), "{t}");
        assert!(!t.contains('@') && !t.contains("]("), "{t}");
        assert!(t.contains(r"\[go\]") && t.contains(r"\*d\*"), "{t}");
        assert_eq!(markdown_inert("my_agent", 80), "my\\_agent");
    }

    /// (FIX-253 review) The Background activity command line masks the flag forms too: long
    /// credential flags, the short password flag of the commands where `-p` is one (`mysql`),
    /// `curl -u`, header-style names and `Authorization: Basic`. A bare `-p` of `ls -p` and a
    /// path that merely contains "token" are not masked.
    #[test]
    fn reason_masks_flag_and_header_forms() {
        let r = reason(
            "curl --token t0k --password p4ss -X POST https://bob:hunter2@x.example \
             -u bob:hunter2 -H 'Cookie: session=abc123' -H 'X-Api-Key: key123' \
             -H 'Authorization: Basic dXNlcjpwYXNz' && mysql -p hush",
            500,
        );
        for leaked in [
            "t0k",
            "p4ss",
            "hunter2",
            "abc123",
            "key123",
            "dXNlcjpwYXNz",
            "hush",
        ] {
            assert!(!r.contains(leaked), "{leaked} leaked in {r}");
        }
        assert!(r.contains("https://***@x.example"), "{r}");
        // False positives stay untouched.
        assert_eq!(
            reason("ls -p src && cat /var/tokens/list.txt", 200),
            "ls -p src && cat /var/tokens/list.txt"
        );
    }

    /// (FIX-265) The common forms a command line carries a credential in. Each case is one
    /// command and the secret in it, which the masked line no longer holds.
    #[test]
    fn reason_masks_the_common_command_line_forms() {
        let cases = [
            // The short password flags, attached and apart, in their command families.
            ("mysql -u root -pS3CRET1 db", "S3CRET1"),
            ("mysqldump -h db -pS3CRET2 --all-databases", "S3CRET2"),
            ("sshpass -p S3CRET3 ssh host", "S3CRET3"),
            ("sshpass -pS3CRET4 ssh host", "S3CRET4"),
            ("redis-cli -h cache -a S3CRET5 ping", "S3CRET5"),
            ("redis-cli -aS3CRET6 ping", "S3CRET6"),
            // curl's user, in every spelling.
            ("curl --user bob:S3CRET7 https://x", "S3CRET7"),
            ("curl --user=bob:S3CRET8 https://x", "S3CRET8"),
            ("curl -ubob:S3CRET9 https://x", "S3CRET9"),
            ("curl -u bob:S3CRET10 https://x", "S3CRET10"),
            ("curl -sSubob:S3CRET11 https://x", "S3CRET11"),
            ("curl -su bob:S3CRET12 https://x", "S3CRET12"),
            ("curl --proxy-user bob:S3CRET13 https://x", "S3CRET13"),
            ("/usr/bin/curl -u bob:S3CRET14 https://x", "S3CRET14"),
            // Long flags with `=`.
            ("tool --password=S3CRET15", "S3CRET15"),
            ("tool --token=S3CRET16", "S3CRET16"),
            // Environment names: the secret word needs no separator before it.
            ("PGPASSWORD=S3CRET17 psql", "S3CRET17"),
            ("MYSQL_PWD=S3CRET18 mysql db", "S3CRET18"),
            ("SSHPASS=S3CRET19 sshpass -e ssh host", "S3CRET19"),
            ("DBPASSWD=S3CRET20 ./run", "S3CRET20"),
            ("GHTOKEN=S3CRET21 gh pr list", "S3CRET21"),
            ("CLIENTSECRET=S3CRET22 ./run", "S3CRET22"),
            ("AWS_SECRET_ACCESSKEY=S3CRET23 aws s3 ls", "S3CRET23"),
            ("export OLDPWD=S3CRET24", "S3CRET24"),
            // Header forms without the space.
            (
                "curl -H 'Authorization:Bearer S3CRET25' https://x",
                "S3CRET25",
            ),
            (
                "curl -H 'Authorization:Basic S3CRET26' https://x",
                "S3CRET26",
            ),
            (
                "curl -H 'Authorization:Token S3CRET27' https://x",
                "S3CRET27",
            ),
            (
                "curl -H \"Proxy-Authorization:Basic S3CRET28\" https://x",
                "S3CRET28",
            ),
            (
                "curl -H 'Authorization: Token S3CRET29' https://x",
                "S3CRET29",
            ),
            ("curl -HAuthorization:Bearer S3CRET30 https://x", "S3CRET30"),
            (
                "curl --header=Authorization:token S3CRET31 https://x",
                "S3CRET31",
            ),
        ];
        let leaked: Vec<String> = cases
            .iter()
            .map(|(command, secret)| (command, secret, reason(command, 500)))
            .filter(|(_, secret, masked)| masked.contains(**secret))
            .map(|(command, _, masked)| format!("{command} -> {masked}"))
            .collect();
        assert!(leaked.is_empty(), "{leaked:#?}");
        // A quoted value with a space in it is one value, to its closing quote.
        for command in [
            "curl -u \"bob:two S3CRET\" https://x",
            "mysql -p'two S3CRET' db",
            "PGPASSWORD=\"two S3CRET\" psql",
            "tool --passphrase=S3CRET",
        ] {
            let masked = reason(command, 500);
            assert!(!masked.contains("S3CRET"), "{command} -> {masked}");
        }
        // The command itself stays readable, and a word that is not a credential stays.
        assert_eq!(
            reason("redis-cli -h cache -a hunter2 ping", 200),
            "redis-cli -h cache -a *** ping"
        );
        assert_eq!(
            reason("ls -a src && ssh -p 22 host && sort -u names.txt", 200),
            "ls -a src && ssh -p 22 host && sort -u names.txt"
        );
    }

    /// (SEC-165) A word that only mentions `authorization:` is masked like any other word, and
    /// a credential glued to the header name is masked too.
    #[test]
    fn reason_masks_words_that_mention_authorization() {
        let cases: [(&str, &[&str]); 7] = [
            (
                r#"curl -d '{"password":"hunter2","authorization":"Bearer S3CRETT"}' https://x"#,
                &["hunter2", "S3CRETT"],
            ),
            ("curl https://bob:hunter2@h?authorization:", &["hunter2"]),
            (
                "echo aub_0123456789abcdef,authorization:",
                &["0123456789abcdef"],
            ),
            ("curl -HAuthorization:S3CRET1 https://x", &["S3CRET1"]),
            (
                "curl --header=Authorization:S3CRET2 https://x",
                &["S3CRET2"],
            ),
            (
                "curl -H'Proxy-Authorization:S3CRET3' https://x",
                &["S3CRET3"],
            ),
            (
                "curl --header='Authorization:S3CRET4' https://x",
                &["S3CRET4"],
            ),
        ];
        let leaked: Vec<String> = cases
            .iter()
            .map(|(command, secrets)| (command, secrets, reason(command, 500)))
            .filter(|(_, secrets, masked)| secrets.iter().any(|s| masked.contains(s)))
            .map(|(command, _, masked)| format!("{command} -> {masked}"))
            .collect();
        assert!(leaked.is_empty(), "{leaked:#?}");
        // The header's name and scheme stay readable.
        assert_eq!(
            reason("curl -HAuthorization:Bearer abc https://x", 200),
            "curl -HAuthorization:Bearer *** https://x"
        );
        assert_eq!(
            reason("curl --header=Authorization:abc https://x", 200),
            "curl --header=Authorization:*** https://x"
        );
    }

    /// (SEC-165) The input is cut before it is masked; the word the cut falls in is dropped, so
    /// that no part of a credential loses what marks it as one.
    #[test]
    fn reason_never_shows_a_part_of_a_cut_word() {
        let long = "S".repeat(200);
        for command in [
            format!("curl https://bob:{long}@host/x"),
            format!("echo one https://bob:{long}@host/x"),
        ] {
            for max in [10, 32, 60] {
                let masked = reason(&command, max);
                assert!(!masked.contains("SS"), "{max}: {masked}");
            }
        }
        // What was whole before the cut stays.
        assert_eq!(
            reason(&format!("curl https://bob:{long}@host/x"), 32),
            "curl…"
        );
    }

    #[test]
    fn a_body_keeps_its_lines_and_spacing() {
        let s = "{\n  \"a\": 1,\n\n\n  \"b\":\t[ ]\r\n}";
        assert_eq!(body(s), s);
    }

    #[test]
    fn a_body_masks_credentials_line_by_line() {
        let json = body("{\n  \"password\": \"hunter2 and more\",\n  \"user\": \"bob\"\n}");
        assert!(
            !json.contains("hunter2") && !json.contains("more"),
            "{json}"
        );
        assert!(json.contains("\"user\": \"bob\""), "{json}");
        assert_eq!(body("{\"key\": \"PROJ-1\"}"), "{\"key\": \"PROJ-1\"}");
        let env = body("DB_HOST=db\nPGPASSWORD=s3cretpw\nAPI_TOKEN=abc123\nNAME=x");
        assert_eq!(env, "DB_HOST=db\nPGPASSWORD=***\nAPI_TOKEN=***\nNAME=x");
        let http = body("GET /x HTTP/1.1\nAuthorization: Bearer abcdef123456\nHost: h");
        assert_eq!(http, "GET /x HTTP/1.1\nAuthorization: Bearer ***\nHost: h");
        // A JSON string that holds an `.env` file.
        let written = body("{\"content\": \"A=1\\nTOKEN=zzz999\"}");
        assert!(!written.contains("zzz999"), "{written}");
    }

    /// Bodies built to make a scan start over at every step: four times the size must cost
    /// about four times as much, not sixteen.
    #[test]
    fn a_hostile_body_costs_in_step_with_its_size() {
        let cost = |unit: &str, size: usize| {
            let input = format!("a{}", unit.repeat(size / unit.len()));
            (0..3)
                .map(|_| {
                    let at = std::time::Instant::now();
                    std::hint::black_box(body(&input));
                    at.elapsed()
                })
                .min()
                .unwrap_or_default()
        };
        for unit in [
            "sk-",
            ",sk-aaaaaaaa",
            "-----END PRIVATE KEY-----\n",
            "token=***",
            ",token=ab",
            "eyJ-",
            "\"token\":1,",
            "password=\"\n",
            "\"token\":***",
        ] {
            let (small, big) = (cost(unit, 64 * 1024), cost(unit, 256 * 1024));
            assert!(
                big < small * 8 + std::time::Duration::from_millis(60),
                "{unit:?}: {small:?} then {big:?}"
            );
        }
    }

    #[test]
    fn a_body_masks_every_pair_of_compact_json() {
        for (raw, want) in [
            (
                r#"{"id":1,"access_token":"abc"}"#,
                r#"{"id":1,"access_token":"***"}"#,
            ),
            (
                r#"{"a":1,"password":42,"accessToken":"x","b":"y"}"#,
                r#"{"a":1,"password":***,"accessToken":"***","b":"y"}"#,
            ),
            (
                r#"{"id":1,"api_key":"a","secret_key":"b","private_key":"c","access_key":"d"}"#,
                r#"{"id":1,"api_key":"***","secret_key":"***","private_key":"***","access_key":"***"}"#,
            ),
            (
                r#"{\"id\":1,\"client_secret\":\"abc\"}"#,
                r#"{\"id\":1,\"client_secret\":\"***\"}"#,
            ),
        ] {
            assert_eq!(body(raw), want);
        }
        let spaced = body(r#"{"id":1,"password":"two words","z":2}"#);
        assert!(
            !spaced.contains("two") && !spaced.contains("words"),
            "{spaced}"
        );
    }

    #[test]
    fn a_body_masks_a_value_past_its_escaped_quotes() {
        for (raw, want) in [
            (
                r#"{"id":1,"password":"ab\"cd","z":2}"#,
                r#"{"id":1,"password":"***","z":2}"#,
            ),
            (
                r#"{"id":1,"password":"ab\\","z":2}"#,
                r#"{"id":1,"password":"***","z":2}"#,
            ),
            (
                r#"{\"id\":1,\"password\":\"ab\\\"cd\",\"z\":2}"#,
                r#"{\"id\":1,\"password\":\"***\",\"z\":2}"#,
            ),
        ] {
            assert_eq!(body(raw), want);
        }
        // Over several words, and as the first pair of its word.
        for raw in [
            r#"{"id":1,"password":"ab \"cd ef gh","z":2}"#,
            r#"{"password":"ab\"cd ef gh"}"#,
            r#"{"password":"ab \"cd\" ef gh"}"#,
        ] {
            let shown = body(raw);
            assert!(!shown.contains("ef") && !shown.contains("gh"), "{shown}");
        }
        // The line after a value that only holds escaped quotes is shown.
        assert_eq!(
            body("password=\"ab\\\"\nnext line"),
            "password=***\nnext line"
        );
    }

    #[test]
    fn a_body_masks_a_pair_whose_name_looks_like_a_token() {
        let shown = body("xapp-my-secret-token=abc123 done");
        assert!(
            !shown.contains("abc123") && shown.ends_with("done"),
            "{shown}"
        );
    }

    #[test]
    fn a_body_keeps_the_names_of_things_that_are_no_secrets() {
        for raw in [
            r#"{"issue_key":"PROJ-1","project_key":"PROJ"}"#,
            "  \"issue_key\": \"PROJ-1\",",
            "issue_key=PROJ-1 space_key: DOCS",
        ] {
            assert_eq!(body(raw), raw);
        }
    }

    #[test]
    fn a_body_masks_tokens_that_stand_alone() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.c2lnbmF0dXJl";
        for token in [
            "ghp_0123456789abcdef0123",
            "gho_0123456789abcdef0123",
            "ghu_0123456789abcdef0123",
            "ghs_0123456789abcdef0123",
            "ghr_0123456789abcdef0123",
            "github_pat_11ABCDEFG0123456789_abcdefgh",
            "glpat-0123456789abcdefghij",
            "AKIAIOSFODNN7EXAMPLE",
            "ASIAIOSFODNN7EXAMPLE",
            "xoxb-1234567890-abcdefgh",
            "xoxp-1234567890-abcdefgh",
            jwt,
        ] {
            let out = body(&format!("got ({token}), done"));
            assert!(!out.contains(&token[8..]), "{token}: {out}");
            assert!(
                out.starts_with("got (") && out.ends_with("), done"),
                "{out}"
            );
        }
        for plain in [
            "ASIAPACIFIC and AKIA alone",
            "ghp_short eyJ.not.a github_pat_ xoxo",
            "desk-reservation task-management",
        ] {
            assert_eq!(body(plain), plain);
        }
    }

    #[test]
    fn a_body_masks_the_later_lines_of_a_quoted_value() {
        let out = body("password=\"first\nsecond-part\nthird\" then\nnext line");
        for hidden in ["first", "second", "third"] {
            assert!(!out.contains(hidden), "{out}");
        }
        assert!(out.contains("then\nnext line"), "{out}");
        // A quote that never closes still ends with its line.
        assert!(body("password=\"abc\nkept").ends_with("\nkept"));
    }

    #[test]
    fn a_body_masks_private_key_blocks_also_cut_ones() {
        let key = "a\n-----BEGIN RSA PRIVATE KEY-----\nMIIEsecretmaterial\n-----END RSA PRIVATE KEY-----\nz";
        let got = body(key);
        assert!(!got.contains("secretmaterial"), "{got}");
        assert!(got.starts_with("a\n") && got.ends_with("\nz"), "{got}");
        assert!(!body("-----BEGIN PRIVATE KEY-----\nMIIEhalf").contains("MIIEhalf"));
        assert!(!body("MIIEtail\n-----END PRIVATE KEY-----\nok").contains("MIIEtail"));
        assert_eq!(
            body("a PRIVATE KEY is mentioned"),
            "a PRIVATE KEY is mentioned"
        );
    }

    #[test]
    fn a_body_has_no_ansi_or_hidden_characters() {
        assert_eq!(body("\u{1b}[31mred\u{1b}[0m \u{202e}x\u{7}"), "red x");
    }

    #[test]
    fn a_body_is_cut_by_its_size_as_json_and_keeps_both_ends() {
        let short = "é\n\"".repeat(10);
        assert_eq!(cut_body(short.clone(), 1_000), (short, 0));
        // Multi-byte text and characters that grow when escaped.
        for unit in ["é", "\n", "\u{1}", "€\"\\"] {
            let long = format!("START{}END", unit.repeat(40_000));
            let (out, cut) = cut_body(long.clone(), 64 * 1024);
            assert!(json_len(&out) <= 64 * 1024, "{unit:?} {}", json_len(&out));
            assert!(out.starts_with("START") && out.ends_with("END"), "{unit:?}");
            assert_eq!(
                cut as usize,
                long.len() - (out.len() - CUT_MARK.len()),
                "{unit:?}"
            );
        }
    }

    #[test]
    fn one_line_basics() {
        assert_eq!(one_line("  a \t b\r\n c  ", 100), "a b c");
        assert_eq!(one_line("a\u{0}b\u{7}c\u{7f}d\u{85}e", 100), "abcd e");
        assert_eq!(
            one_line("a\u{200B}b\u{202E}c\u{2066}d\u{061C}e\u{FEFF}", 100),
            "abcde"
        );
        assert_eq!(one_line("abcdef", 4), "abc…");
        assert_eq!(one_line("abcd", 4), "abcd");
        assert_eq!(one_line("abc def", 5), "abc…");
        assert_eq!(one_line("abc", 0), "");
        assert_eq!(one_line("é€😀xyz", 4), "é€😀…");
    }

    #[test]
    fn block_basics() {
        assert_eq!(block("a\n\n\n\nb", 100), "a\n\nb");
        assert_eq!(block("\n a  \n  b \n", 100), "a\nb");
        assert_eq!(block("a \r\n b", 100), "a\nb");
        assert_eq!(block("a\u{200B}\nb", 100), "a\nb");
    }

    #[test]
    fn label_clamps_80() {
        assert_eq!(label(&"x".repeat(200)).chars().count(), 80);
    }

    #[test]
    fn markdown_escapes() {
        assert_eq!(
            markdown_as_data("[hi](http://evil.example/x) <b>*x*</b>", 200),
            "\\[hi\\]\\(http://evil.example/x\\) \\<b\\>\\*x\\*\\</b\\>"
        );
        assert_eq!(
            markdown_as_data("1. a\n- b\n# c", 100),
            "1\\. a\n\\- b\n\\# c"
        );
        assert_eq!(markdown_as_data("a\u{202E}b", 100), "ab");
    }

    fn clean(s: &str, allow_nl: bool) -> bool {
        s.chars().all(|c| {
            !is_stripped(c) && !(c.is_control() && !(allow_nl && c == '\n'))
                && !matches!(u32::from(c), 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0x061C | 0xFEFF | 0x2028 | 0x2029)
        })
    }

    proptest! {
        #[test]
        fn one_line_props(s in any::<String>(), max in 0usize..200) {
            let o = one_line(&s, max);
            prop_assert!(o.chars().count() <= max);
            prop_assert!(!o.contains('\n'));
            prop_assert!(clean(&o, false));
            prop_assert_eq!(o.trim(), o.as_str());
            prop_assert!(!o.contains("  "));
        }

        #[test]
        fn block_props(s in any::<String>(), max in 0usize..200) {
            let o = block(&s, max);
            prop_assert!(o.chars().count() <= max);
            prop_assert!(clean(&o, true));
            prop_assert!(!o.contains("\n\n\n"));
        }

        #[test]
        fn label_and_markdown_props(s in any::<String>(), max in 0usize..200) {
            prop_assert!(label(&s).chars().count() <= 80);
            let m = markdown_as_data(&s, max);
            prop_assert!(clean(&m, true));
            prop_assert!(!m.contains("\n\n\n"));
        }

        #[test]
        fn reason_props(s in any::<String>(), max in 0usize..300) {
            let o = reason(&s, max);
            prop_assert!(o.chars().count() <= max);
            prop_assert!(!o.contains('\n'));
            prop_assert!(clean(&o, false));
        }

        #[test]
        fn idempotent_one_line(s in any::<String>()) {
            let o = one_line(&s, 1000);
            prop_assert_eq!(one_line(&o, 1000), o);
        }
    }
}
