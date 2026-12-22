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
    let (line, cut) = whole_words(s, max.saturating_mul(2).max(64));
    // The command families the short flags are read in: the command may appear anywhere
    // (`&& mysql …`, `/usr/bin/curl …`).
    let mut family = Families::default();
    let mut out: Vec<String> = Vec::new();
    let mut pending = Pending::Nothing;
    // A masked value that opened a quote: the words up to the closing one belong to it.
    let mut quoted: Option<char> = None;
    for word in line.split(' ') {
        if let Some(q) = quoted {
            if word.contains(q) {
                quoted = None;
            }
            continue;
        }
        let lower = word.to_ascii_lowercase();
        family.note(&lower);
        match pending {
            Pending::Header => {
                // `Authorization: Basic x`: the scheme word is shown, its credential masked.
                if SCHEMES.contains(&lower.as_str()) || lower == "bearer:" {
                    out.push(word.to_owned());
                    continue;
                }
                pending = Pending::Nothing;
                quoted = open_quote(word);
                out.push("***".into());
                continue;
            }
            Pending::Value => {
                // A scheme word as a flag's value is masked too, and so is what follows it.
                if lower != "bearer" && lower != "basic" {
                    pending = Pending::Nothing;
                }
                quoted = open_quote(word);
                out.push("***".into());
                continue;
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
                pending = Pending::Header;
                out.push(word.to_owned());
            } else {
                quoted = open_quote(value);
                out.push(format!("{}***", &word[..value_at]));
            }
            continue;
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
            pending = Pending::Header;
            out.push(word.to_owned());
            continue;
        }
        if SECRET_FLAGS.contains(&lower.as_str()) {
            pending = Pending::Value;
            out.push(word.to_owned());
            continue;
        }
        if let Some(short) = family.flag(word) {
            if short.value_follows {
                pending = Pending::Value;
            }
            quoted = short.quoted;
            out.push(short.shown);
            continue;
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
        // A provider's secret key standing alone (`sk-…`, as AI providers issue them).
        w = mask_provider_keys(w);
        // key=value / key:value pairs (the long flags' `=` form: `--password=x`).
        for sep in ['=', ':'] {
            if let Some(i) = w.find(sep) {
                let k = w[..i]
                    .trim_start_matches(['"', '\'', '{', '(', '[', '-'])
                    .to_ascii_lowercase();
                let k = k.trim_end_matches(['"', '\'']);
                let secret = secret_name(k, &SECRET_KEYS)
                    || (sep == '='
                        && (ENV_ENDINGS.iter().any(|e| k.ends_with(e)) || k == "passphrase"));
                if !w[i + 1..].is_empty() && secret {
                    quoted = quoted.or_else(|| open_quote(&w[i + 1..]));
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
        let mut from = 0;
        while let Some(i) = w[from..].find('=').map(|i| from + i) {
            from = i + 1;
            let k = w[..i]
                .rsplit(|c| !is_key_char(c))
                .next()
                .unwrap_or_default()
                .trim_start_matches('-')
                .to_ascii_lowercase();
            let secret = secret_name(&k, &SECRET_KEYS)
                || ENV_ENDINGS.iter().any(|e| k.ends_with(e))
                || k == "passphrase";
            // The value ends where the next pair begins; an `&` of its own belongs to it.
            let value = &w[i + 1..];
            let len = value
                .match_indices('&')
                .find(|(j, _)| {
                    value[j + 1..]
                        .trim_start_matches(is_key_char)
                        .starts_with('=')
                })
                .map_or(value.len(), |(j, _)| j);
            if secret && len > 0 && !value[..len].starts_with("***") {
                quoted = quoted.or_else(|| open_quote(&value[..len]));
                w.replace_range(i + 1..i + 1 + len, "***");
            }
        }
        // A bare header or flag name in front of its value (`Authorization: x`, `Cookie: x`,
        // `X-Api-Key: x` — header names compound: `x-api-key` ends with `-key`).
        let name = word
            .trim_matches(|c: char| c == '\'' || c == '"')
            .to_ascii_lowercase();
        if name.ends_with(':')
            && (secret_name(name.trim_end_matches(':'), &SECRET_KEYS)
                || name.trim_end_matches(':') == "cookie")
        {
            pending = Pending::Header;
        }
        if mentions {
            pending = Pending::Header;
        }
        out.push(w);
    }
    let mut masked = out.join(" ");
    if cut {
        masked.push('…');
    }
    clamp(masked, max)
}

/// A character of a key, a token or a pair's name.
fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

/// `word` with every `sk-…` key in it masked: `sk-` not after a letter or digit (a percent escape
/// such as `%3D` is neither), followed by at least eight key characters (`desk-…`, `task-…` are
/// words).
fn mask_provider_keys(mut word: String) -> String {
    const PREFIX: &str = "sk-";
    let mut from = 0;
    while let Some(i) = word[from..].find(PREFIX).map(|i| from + i) {
        let start = i + PREFIX.len();
        let len = word[start..]
            .find(|c| !is_key_char(c))
            .unwrap_or(word.len() - start);
        let inside_a_word = word[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        let escaped = matches!(word.as_bytes()[..i], [.., b'%', a, b]
            if a.is_ascii_hexdigit() && b.is_ascii_hexdigit());
        if len >= 8 && (!inside_a_word || escaped) {
            word.replace_range(start..start + len, "***");
        }
        from = start;
    }
    word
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
#[derive(Clone, Copy)]
enum Pending {
    Nothing,
    /// A flag's value.
    Value,
    /// The value behind a header name or a scheme word: a scheme word in front of it stays.
    Header,
}

/// The quote a masked value opened and did not close.
fn open_quote(value: &str) -> Option<char> {
    let q = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    (!value[1..].contains(q)).then_some(q)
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
