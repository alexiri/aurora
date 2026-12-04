//! (P6-CARD-1) The pure parts of an approval card's lookups (`docs/09 §3.4 approvals`): the
//! pattern a value of the held request must match before a lookup may use it, the `get`
//! template, and a lookup's names. The package linter, the card engine, the fixture runner and
//! the gateway's executor all use these same functions, so what the linter accepts is exactly
//! what the executor builds.
//!
//! Nothing here is clever on purpose. A pattern is not a regular expression but one anchored
//! character class with a length bound, so no value that matches can carry a `/`, a `.`, a `%`,
//! a `?`, a space or anything else that changes the meaning of a path or adds a query.

use crate::manifest::Pages;
use aurora_core::limits::{
    CARD_HINT_HEADER_MAX, CARD_HINTS_MAX, CARD_LOOKUP_GET_MAX, CARD_LOOKUP_VAR_MAX,
};
use std::collections::BTreeMap;

/// (P6-CARD-3) The prefix of a placeholder that stands for a context hint: `{hint.<name>}`.
pub const HINT_PREFIX: &str = "hint.";
/// (P6-CARD-3) The request header a caller states context hints in. The gateway reads it and,
/// like every `x-aurora-*` header, never forwards it.
pub const CONTEXT_HEADER: &str = "x-aurora-context";

/// (P6-CARD-4) The longest `heading` of a card field.
pub const HEADING_MAX: usize = 120;

/// (P6-CARD-4) One part of a field's `heading`: words of the package, or the value of a `take`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadingPart {
    Words(String),
    Take(String),
}

/// (P6-CARD-4) A `heading`: one line of at most [`HEADING_MAX`] characters in which `{` and `}`
/// stand only around a take's name. `None` for anything else.
#[must_use]
pub fn parse_heading(h: &str) -> Option<Vec<HeadingPart>> {
    if h.is_empty() || h.chars().count() > HEADING_MAX || h.chars().any(char::is_control) {
        return None;
    }
    let mut out = Vec::new();
    let mut rest = h;
    while let Some(at) = rest.find(['{', '}']) {
        let (words, tail) = rest.split_at(at);
        let (name, after) = tail.strip_prefix('{')?.split_once('}')?;
        if !valid_name(name) {
            return None;
        }
        if !words.is_empty() {
            out.push(HeadingPart::Words(words.to_owned()));
        }
        out.push(HeadingPart::Take(name.to_owned()));
        rest = after;
    }
    if !rest.is_empty() {
        out.push(HeadingPart::Words(rest.to_owned()));
    }
    Some(out)
}

/// `[a-z][a-z0-9_]{0,31}`: a lookup, variable or `take` name.
#[must_use]
pub fn valid_name(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=32).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// (P6-CARD-3) The values a request states in its one `X-Aurora-Context` header:
/// `name=value` pairs separated by `;` (blanks around names, values and separators, and one
/// trailing `;`, are allowed). `None` for anything else, so that no value of a header with two
/// readings is ever used: a name that is not exactly a lookup name (case included), a name
/// given twice, a value that is not 1..=`CARD_LOOKUP_VAR_MAX` letters, digits, `_` or `-`, more
/// than `CARD_HINTS_MAX` pairs, or a value longer than `CARD_HINT_HEADER_MAX`.
#[must_use]
pub fn parse_context(v: &str) -> Option<BTreeMap<String, String>> {
    if v.len() > CARD_HINT_HEADER_MAX {
        return None;
    }
    let blank = |c: char| c == ' ' || c == '\t';
    let v = v.trim_matches(blank);
    let v = v.strip_suffix(';').unwrap_or(v);
    let mut out = BTreeMap::new();
    for pair in v.split(';') {
        let (name, value) = pair.split_once('=')?;
        let (name, value) = (name.trim_matches(blank), value.trim_matches(blank));
        let plain = (1..=CARD_LOOKUP_VAR_MAX).contains(&value.len())
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid_name(name) || !plain || out.insert(name.to_owned(), value.to_owned()).is_some() {
            return None;
        }
    }
    (out.len() <= CARD_HINTS_MAX).then_some(out)
}

/// (P6-CARD-3) The steps of a pointer (still escaped, which `lookup` of a one-step pointer
/// reads as they are).
fn steps(p: &str) -> Vec<&str> {
    p.split('/').skip(1).collect()
}

/// (P6-CARD-3) A `find`'s `each`: a pointer ending in `*`.
#[must_use]
pub fn valid_each_pointer(p: &str) -> bool {
    p.starts_with('/')
        && p.len() <= 200
        && !p.chars().any(char::is_control)
        && steps(p).last() == Some(&"*")
}

/// (P6-CARD-3) A `take` of a `find` lookup: a pointer that leads through the same list as
/// `each` up to its last `*` (so each of its `*` is bound by the element found), and has one.
#[must_use]
pub fn valid_find_take(each: &str, take: &str) -> bool {
    if !take.starts_with('/') || take.len() > 200 || take.chars().any(char::is_control) {
        return false;
    }
    let (e, t) = (steps(each), steps(take));
    t.iter()
        .rposition(|s| *s == "*")
        .is_some_and(|last| e.len() > last && e[..=last] == t[..=last])
}

/// (P6-CARD-3) A paging parameter name.
#[must_use]
pub fn valid_page_param(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// (P6-CARD-3) The `get` of page `n` (from 1) of a `find` lookup whose rendered `get` is
/// `target`.
#[must_use]
pub fn page_target(target: &str, pages: &Pages, n: u32) -> String {
    let join = if target.contains('?') { '&' } else { '?' };
    format!(
        "{target}{join}{}={}&{}={n}",
        pages.size_param, pages.size, pages.param
    )
}

/// A JSON pointer naming exactly one place (no `*` step), at most 200 characters.
#[must_use]
pub fn valid_take_pointer(p: &str) -> bool {
    p.starts_with('/')
        && p.len() <= 200
        && !p.chars().any(char::is_control)
        && !p.split('/').skip(1).any(|s| s == "*")
}

/// One accepted piece of a character class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Range(u8, u8),
    One(u8),
}

/// An anchored, bounded character class: `^[0-9]{1,12}$`, `^[0-9a-f-]{36}$`,
/// `^[a-z0-9_-]{1,64}$`. Letters, digits, `_` and `-` only, so a matching value is one path
/// segment (or one query value) with nothing in it a URL treats specially.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarPattern {
    items: Vec<Item>,
    min: usize,
    max: usize,
}

impl VarPattern {
    /// `None` for anything outside the grammar (the linter's `lookup_var_pattern_invalid`).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let rest = s.strip_prefix("^[")?;
        let (class, bounds) = rest.split_once("]{")?;
        let bounds = bounds.strip_suffix("}$")?;
        let (min, max) = match bounds.split_once(',') {
            Some((a, b)) => (
                a.trim().parse::<usize>().ok()?,
                b.trim().parse::<usize>().ok()?,
            ),
            None => {
                let n = bounds.trim().parse::<usize>().ok()?;
                (n, n)
            }
        };
        if min == 0 || min > max || max > CARD_LOOKUP_VAR_MAX {
            return None;
        }
        let c = class.as_bytes();
        if c.is_empty() || !c.is_ascii() {
            return None;
        }
        let alnum = |b: u8| b.is_ascii_alphanumeric();
        let mut items = Vec::new();
        let mut i = 0;
        while i < c.len() {
            let b = c[i];
            if alnum(b) && c.get(i + 1) == Some(&b'-') && c.get(i + 2).is_some_and(|e| alnum(*e)) {
                let e = c[i + 2];
                let same_kind = (b.is_ascii_digit() && e.is_ascii_digit())
                    || (b.is_ascii_lowercase() && e.is_ascii_lowercase())
                    || (b.is_ascii_uppercase() && e.is_ascii_uppercase());
                if !same_kind || b > e {
                    return None;
                }
                items.push(Item::Range(b, e));
                i += 3;
            } else if alnum(b) || b == b'_' {
                items.push(Item::One(b));
                i += 1;
            } else if b == b'-' && i + 1 == c.len() {
                // A hyphen is a member only as the last character of the class.
                items.push(Item::One(b));
                i += 1;
            } else {
                return None;
            }
        }
        Some(Self { items, min, max })
    }

    /// Whether the whole of `v` is inside the class and within the bounds.
    #[must_use]
    pub fn matches(&self, v: &str) -> bool {
        let n = v.len();
        n >= self.min
            && n <= self.max
            && v.bytes().all(|b| {
                self.items.iter().any(|it| match *it {
                    Item::Range(a, z) => (a..=z).contains(&b),
                    Item::One(x) => x == b,
                })
            })
    }
}

/// A piece of a parsed `get` template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Var(String),
}

/// Why a `get` template is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GetError {
    TooLong,
    NotAPath,
    /// A `//`, a `.` or `..` segment, a `%`, a `\`, a `#`, a space, a control or non-ASCII
    /// character in the static text.
    Forbidden(&'static str),
    /// `{` or `}` that is not a whole `{name}`.
    Placeholder,
    UnknownVar(String),
}

/// The `get` template of a lookup, parsed. `vars` are the names the lookup declares and
/// `hints` those of its approval entry's context hints (`{hint.<name>}`, whose [`Piece::Var`]
/// keeps the prefix, so it can never be taken for a variable).
///
/// # Errors
/// [`GetError`] when the template could place a host, a second segment, a dot segment or an
/// unplanned query in the address, or names a variable the lookup does not declare.
pub fn parse_get(get: &str, vars: &[&str], hints: &[&str]) -> Result<Vec<Piece>, GetError> {
    if get.len() > CARD_LOOKUP_GET_MAX {
        return Err(GetError::TooLong);
    }
    // `/x`, never a scheme, a host or a protocol-relative `//host`.
    if !get.starts_with('/') || get.starts_with("//") {
        return Err(GetError::NotAPath);
    }
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut rest = get;
    while !rest.is_empty() {
        let at = rest.find(['{', '}']).unwrap_or(rest.len());
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.is_empty() {
            break;
        }
        let Some(inner) = rest.strip_prefix('{') else {
            return Err(GetError::Placeholder);
        };
        let (name, after) = inner.split_once('}').ok_or(GetError::Placeholder)?;
        let (known, bare) = match name.strip_prefix(HINT_PREFIX) {
            Some(h) => (hints.contains(&h), h),
            None => (vars.contains(&name), name),
        };
        if !valid_name(bare) {
            return Err(GetError::Placeholder);
        }
        if !known {
            return Err(GetError::UnknownVar(name.to_owned()));
        }
        if !text.is_empty() {
            pieces.push(Piece::Text(std::mem::take(&mut text)));
        }
        pieces.push(Piece::Var(name.to_owned()));
        rest = after;
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    check_static(&pieces)?;
    Ok(pieces)
}

fn check_static(pieces: &[Piece]) -> Result<(), GetError> {
    // The static text with every variable standing for one safe character, so that `//` and
    // dot segments are judged across a placeholder too.
    let mut flat = String::new();
    for p in pieces {
        match p {
            Piece::Text(t) => flat.push_str(t),
            Piece::Var(_) => flat.push('v'),
        }
    }
    for c in flat.chars() {
        if !c.is_ascii() || c.is_ascii_control() || c == ' ' {
            return Err(GetError::Forbidden(
                "a space, control or non-ASCII character",
            ));
        }
        match c {
            '%' => return Err(GetError::Forbidden("`%`")),
            '\\' => return Err(GetError::Forbidden("`\\`")),
            '#' => return Err(GetError::Forbidden("`#`")),
            _ => {}
        }
    }
    let (path, query) = match flat.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (flat.as_str(), None),
    };
    if query.is_some_and(|q| q.contains('?')) {
        return Err(GetError::Forbidden("a second `?`"));
    }
    if path.contains("//") || path.split('/').skip(1).any(|s| s == "." || s == "..") {
        return Err(GetError::Forbidden("an empty or dot segment"));
    }
    // A variable never stands in the place of the query's `&`/`=` structure: they are static text.
    Ok(())
}

/// The path (and query) a template makes for `values`, which the caller has already checked
/// against each variable's [`VarPattern`]. `None` when a variable has no value, or when the
/// result, rechecked as a whole, is not one plain path: a second line of defence behind the
/// patterns.
#[must_use]
pub fn render_get(pieces: &[Piece], values: &BTreeMap<String, String>) -> Option<String> {
    let mut out = String::new();
    for p in pieces {
        match p {
            Piece::Text(t) => out.push_str(t),
            Piece::Var(n) => out.push_str(values.get(n)?),
        }
    }
    let path = out.split('?').next()?;
    let ok = out.starts_with('/')
        && !out.starts_with("//")
        && out.len() <= CARD_LOOKUP_GET_MAX + CARD_LOOKUP_VAR_MAX
        && !path.contains("//")
        && !path.split('/').skip(1).any(|s| s == "." || s == "..")
        && out
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'%' | b'\\' | b'#'));
    ok.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_accept_only_the_grammar() {
        for good in [
            "^[0-9]{1,12}$",
            "^[0-9a-f-]{36}$",
            "^[a-z0-9_-]{1,64}$",
            "^[A-Za-z0-9]{8}$",
        ] {
            assert!(VarPattern::parse(good).is_some(), "{good}");
        }
        for bad in [
            "[0-9]{1,12}",
            "^[0-9]+$",
            "^[0-9]*$",
            "^[0-9]{0,12}$",
            "^[0-9]{1,129}$",
            "^[0-9]{3,2}$",
            "^.{1,12}$",
            "^[0-9.]{1,12}$",
            "^[0-9/]{1,12}$",
            "^[^a]{1,12}$",
            "^[a-Z]{1,2}$",
            "^[9-0]{1,2}$",
            "^[0-9]{1,12}",
            "^(a|b){1,2}$",
            "^[é]{1,2}$",
            "^[-a]{1,2}$",
            "",
        ] {
            assert!(VarPattern::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_matching_value_is_one_plain_segment() {
        let p = VarPattern::parse("^[0-9]{1,12}$").expect("pattern");
        assert!(p.matches("1234"));
        for bad in [
            "",
            "1/2",
            "..",
            "1.2",
            "%2e",
            "%2f",
            "1 ",
            " 1",
            "1\n",
            "١٢٣",
            "1234567890123",
            "1?x=y",
            "1#",
            "1\\2",
            "a",
        ] {
            assert!(!p.matches(bad), "{bad:?}");
        }
        let u = VarPattern::parse("^[0-9a-f-]{36}$").expect("uuid");
        assert!(u.matches("123e4567-e89b-12d3-a456-426614174000"));
        assert!(!u.matches("123e4567-e89b-12d3-a456-42661417400"));
    }

    #[test]
    fn the_context_header_has_one_reading_or_none() {
        let ok = |v: &str| parse_context(v).expect(v);
        let two = ok("project=123; merge_request=45");
        assert_eq!(two["project"], "123");
        assert_eq!(two["merge_request"], "45");
        for same in [
            "project=123;merge_request=45",
            "  project = 123 ;\tmerge_request =45 ; ",
            "merge_request=45; project=123",
        ] {
            assert_eq!(ok(same), two, "{same:?}");
        }
        let long = format!("a={}", "1".repeat(CARD_LOOKUP_VAR_MAX + 1));
        let many = "a=1;b=1;c=1;d=1;e=1";
        let huge = format!("a={}", " ".repeat(CARD_HINT_HEADER_MAX));
        for bad in [
            "",
            ";",
            "project",
            "project=",
            "=1",
            "project=1; project=2",
            "project=1; project=1",
            "Project=1",
            "PROJECT=1",
            "project=1, merge_request=2",
            "project=1;;merge_request=2",
            "project=1;;",
            "project=\"1\"",
            "project=1/2",
            "project=..",
            "project=%32",
            "project=1 2",
            "project=1?x",
            "project=é",
            "project=1; junk",
            "pro ject=1",
            &long,
            many,
            &huge,
        ] {
            assert!(parse_context(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn find_pointers() {
        let each = "/*/notes/*/suggestions/*";
        assert!(valid_each_pointer(each) && valid_each_pointer("/items/*"));
        for bad in ["", "/items", "*", "/a/*/b"] {
            assert!(!valid_each_pointer(bad), "{bad}");
        }
        for good in [
            "/*/notes/*/suggestions/*/to_content",
            "/*/notes/*/position/new_path",
            "/*/id",
            "/*/notes/*/suggestions/*",
        ] {
            assert!(valid_find_take(each, good), "{good}");
        }
        for bad in [
            "/notes",
            "/0/id",
            "/*/other/*/id",
            "/*/notes/*/other/*/id",
            "/*/notes/*/suggestions/*/lines/*",
            "x/*",
        ] {
            assert!(!valid_find_take(each, bad), "{bad}");
        }
        let pages = Pages {
            param: "page".into(),
            size_param: "per_page".into(),
            size: 100,
        };
        assert_eq!(page_target("/a", &pages, 1), "/a?per_page=100&page=1");
        assert_eq!(
            page_target("/a?x=1", &pages, 3),
            "/a?x=1&per_page=100&page=3"
        );
    }

    #[test]
    fn hint_placeholders() {
        let p = parse_get("/p/{hint.project}/{id}", &["id"], &["project"]).expect("parse");
        assert!(p.contains(&Piece::Var("hint.project".into())));
        for bad in [
            "/p/{hint.other}",
            "/p/{project}",
            "/p/{hint.}",
            "/p/{hint.Project}",
            "/p/{hint.a.b}",
        ] {
            assert!(parse_get(bad, &[], &["project"]).is_err(), "{bad}");
        }
    }

    #[test]
    fn get_templates() {
        let vars = ["id"];
        let parse_get = |g: &str, v: &[&str]| super::parse_get(g, v, &[]);
        assert!(parse_get("/rooms/api/bookings/{id}", &vars).is_ok());
        assert!(parse_get("/a/{id}/b?expand=room", &vars).is_ok());
        assert!(parse_get("/a?x={id}", &vars).is_ok());
        for bad in [
            "rooms/{id}",
            "//evil/{id}",
            "https://evil/{id}",
            "/a/../{id}",
            "/a/./{id}",
            "/a//{id}",
            "/a/{id}#x",
            "/a/%2e%2e/{id}",
            "/a\\{id}",
            "/a/{other}",
            "/a/{id",
            "/a/id}",
            "/a/{Id}",
            "/a b/{id}",
            "/a/é/{id}",
            "/a?x=1?y=2/{id}",
        ] {
            assert!(parse_get(bad, &vars).is_err(), "{bad}");
        }
    }

    #[test]
    fn rendering_rechecks_the_whole() {
        let pieces = parse_get("/a/{id}/b", &["id"], &[]).expect("parse");
        let mut v = BTreeMap::new();
        v.insert("id".to_owned(), "42".to_owned());
        assert_eq!(render_get(&pieces, &v).as_deref(), Some("/a/42/b"));
        v.insert("id".to_owned(), "..".to_owned());
        assert!(render_get(&pieces, &v).is_none());
        v.insert("id".to_owned(), "x/y".to_owned());
        assert_eq!(render_get(&pieces, &v).as_deref(), Some("/a/x/y/b"));
        // ...which is why the pattern is checked first: this value never passes it.
        assert!(
            !VarPattern::parse("^[a-z0-9]{1,8}$")
                .expect("p")
                .matches("x/y")
        );
        v.clear();
        assert!(render_get(&pieces, &v).is_none());
    }
}
