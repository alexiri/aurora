//! Path patterns (07 §Matching primitives). Query strings never participate.
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathPatternError {
    #[error("path pattern must start with '/'")]
    NoLeadingSlash,
    #[error("'**' is only allowed as the last segment")]
    DoubleStarNotLast,
    #[error("'*' is only allowed alone or as a trailing segment-prefix wildcard")]
    BadWildcard,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Seg {
    Lit(String),
    Prefix(String),
    One,
    /// One segment that is an unsigned decimal number as it is written, with no leading zero
    /// ([`PathPattern::with_numbers`]).
    Number,
    Rest,
}

/// The segment is an unsigned decimal number: `0`, or ASCII digits that start with no zero. A
/// server reads `007` as 7, which is not what the address shows.
fn is_number(s: &str) -> bool {
    s == "0" || (!s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPattern {
    raw: String,
    segs: Option<Vec<Seg>>,
}

fn split(path: &str) -> Vec<&str> {
    let path = path.split('?').next().unwrap_or("");
    let rest = path.strip_prefix('/').unwrap_or(path);
    // (FIX-109, 07 §Matching primitives) One trailing `/` is not significant: `/a/b` and `/a/b/`
    // are the same path to most frameworks, so a block on `/v1/users` must also stop
    // `/v1/users/` ("doubt only tightens"). A second empty segment (`/a//`) still counts.
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        Vec::new()
    } else {
        rest.split('/').collect()
    }
}

fn compile(s: &str) -> Result<Vec<Seg>, PathPatternError> {
    if !s.starts_with('/') {
        return Err(PathPatternError::NoLeadingSlash);
    }
    let parts = split(s);
    let n = parts.len();
    let mut out = Vec::with_capacity(n);
    for (i, p) in parts.into_iter().enumerate() {
        out.push(match p {
            "**" if i + 1 == n => Seg::Rest,
            "**" => return Err(PathPatternError::DoubleStarNotLast),
            "*" => Seg::One,
            _ if p.contains('*') => match p.strip_suffix('*') {
                Some(pre) if !pre.contains('*') => Seg::Prefix(pre.to_owned()),
                _ => return Err(PathPatternError::BadWildcard),
            },
            _ => Seg::Lit(p.to_owned()),
        });
    }
    Ok(out)
}

impl PathPattern {
    pub fn parse(s: &str) -> Result<Self, PathPatternError> {
        Ok(Self {
            raw: s.to_owned(),
            segs: Some(compile(s)?),
        })
    }

    /// Runtime construction: invalid patterns match nothing.
    pub fn lenient(s: &str) -> Self {
        Self {
            raw: s.to_owned(),
            segs: compile(s).ok(),
        }
    }

    /// The same pattern with the `*` segments at `positions` (1 = the first segment) matching
    /// only an unsigned decimal number, written `{n}` in [`PathPattern::as_str`]. A position
    /// that is no `*` segment makes the pattern invalid: it matches nothing. For patterns made
    /// where they are used: the `{n}` form is no syntax that [`PathPattern::parse`] reads back.
    #[must_use]
    pub fn with_numbers(mut self, positions: &[u8]) -> Self {
        if positions.is_empty() {
            return self;
        }
        self.segs = self.segs.and_then(|mut segs| {
            for &p in positions {
                match segs.get_mut(usize::from(p).checked_sub(1)?)? {
                    s @ (Seg::One | Seg::Number) => *s = Seg::Number,
                    _ => return None,
                }
            }
            let raw: Vec<&str> = split(&self.raw)
                .into_iter()
                .zip(&segs)
                .map(|(text, s)| if *s == Seg::Number { "{n}" } else { text })
                .collect();
            self.raw = format!("/{}", raw.join("/"));
            Some(segs)
        });
        self
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn is_valid(&self) -> bool {
        self.segs.is_some()
    }

    /// Every path `other` matches, this pattern matches too. An invalid pattern matches
    /// nothing, so it covers only another that does.
    pub fn covers(&self, other: &PathPattern) -> bool {
        let Some(theirs) = &other.segs else {
            return true;
        };
        let Some(ours) = &self.segs else { return false };
        let mut i = 0;
        loop {
            match (ours.get(i), theirs.get(i)) {
                (Some(Seg::Rest), _) | (None, None) => return true,
                (Some(Seg::One), Some(Seg::Lit(l))) if !l.is_empty() => {}
                (Some(Seg::One), Some(Seg::One | Seg::Prefix(_) | Seg::Number)) => {}
                (Some(Seg::Number), Some(Seg::Number)) => {}
                (Some(Seg::Number), Some(Seg::Lit(l))) if is_number(l) => {}
                (Some(Seg::Prefix(p)), Some(Seg::Lit(l) | Seg::Prefix(l)))
                    if l.starts_with(p.as_str()) => {}
                (Some(Seg::Lit(a)), Some(Seg::Lit(b))) if a == b => {}
                _ => return false,
            }
            i += 1;
        }
    }

    /// Some path matches both patterns.
    pub fn overlaps(&self, other: &PathPattern) -> bool {
        let (Some(a), Some(b)) = (&self.segs, &other.segs) else {
            return false;
        };
        let mut i = 0;
        loop {
            match (a.get(i), b.get(i)) {
                (Some(Seg::Rest), _) | (_, Some(Seg::Rest)) | (None, None) => return true,
                (None, _) | (_, None) => return false,
                (Some(x), Some(y)) => {
                    let meet = match (x, y) {
                        (Seg::Lit(l), Seg::Lit(m)) => l == m,
                        (Seg::Lit(l), Seg::Prefix(p)) | (Seg::Prefix(p), Seg::Lit(l)) => {
                            l.starts_with(p.as_str())
                        }
                        (Seg::Prefix(p), Seg::Prefix(q)) => {
                            p.starts_with(q.as_str()) || q.starts_with(p.as_str())
                        }
                        (Seg::Lit(l), Seg::One) | (Seg::One, Seg::Lit(l)) => !l.is_empty(),
                        (Seg::Lit(l), Seg::Number) | (Seg::Number, Seg::Lit(l)) => is_number(l),
                        // A number starts with this prefix only if the prefix is one itself.
                        (Seg::Prefix(p), Seg::Number) | (Seg::Number, Seg::Prefix(p)) => {
                            p.is_empty() || is_number(p)
                        }
                        _ => true,
                    };
                    if !meet {
                        return false;
                    }
                }
            }
            i += 1;
        }
    }

    /// `path` is already normalized; a query suffix is ignored defensively.
    pub fn matches(&self, path: &str) -> bool {
        self.matches_with(path, false)
    }

    /// [`PathPattern::matches`] with the literal text of the segments (and the prefix of a
    /// trailing-`*` segment) compared without ASCII case: for a server that routes paths without
    /// regard to case, where an upper-case spelling must not escape a pattern that refuses.
    pub fn matches_ignore_case(&self, path: &str) -> bool {
        self.matches_with(path, true)
    }

    fn matches_with(&self, path: &str, fold: bool) -> bool {
        let Some(segs) = &self.segs else { return false };
        let same = |a: &str, b: &str| {
            if fold {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        };
        let parts = split(path);
        let mut i = 0;
        for (k, seg) in segs.iter().enumerate() {
            match seg {
                Seg::Rest => return k + 1 == segs.len(),
                Seg::One => {
                    if parts.get(i).is_none_or(|s| s.is_empty()) {
                        return false;
                    }
                }
                Seg::Number => {
                    if !parts.get(i).is_some_and(|s| is_number(s)) {
                        return false;
                    }
                }
                Seg::Lit(l) => {
                    if !parts.get(i).is_some_and(|s| same(s, l)) {
                        return false;
                    }
                }
                Seg::Prefix(pre) => {
                    if !parts
                        .get(i)
                        .is_some_and(|s| s.get(..pre.len()).is_some_and(|h| same(h, pre)))
                    {
                        return false;
                    }
                }
            }
            i += 1;
        }
        i == parts.len()
    }
}

impl Serialize for PathPattern {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.raw)
    }
}

impl<'de> Deserialize<'de> for PathPattern {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self::lenient(&String::deserialize(d)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn m(p: &str, path: &str) -> bool {
        PathPattern::parse(p).unwrap().matches(path)
    }

    #[test]
    fn examples() {
        assert!(m("/v1/users", "/v1/users"));
        // (FIX-109) A trailing `/` is not significant, on the path and on the pattern.
        assert!(m("/v1/users", "/v1/users/"));
        assert!(m("/v1/users/", "/v1/users"));
        assert!(m("/v1/users/", "/v1/users/"));
        assert!(
            !m("/v1/users", "/v1/users//"),
            "a second empty segment still counts"
        );
        assert!(
            !m("/v1/*", "/v1/"),
            "a wildcard segment still needs a segment"
        );
        assert!(!m("/v1/users", "/v1/users/1"));
        assert!(m("/v1/*/x", "/v1/a/x"));
        assert!(!m("/v1/*/x", "/v1//x"));
        assert!(!m("/v1/*", "/v1"));
        assert!(m("/v1/**", "/v1"));
        assert!(m("/v1/**", "/v1/a/b/c"));
        assert!(!m("/v1/**", "/v2/a"));
        assert!(m("/**", "/"));
        assert!(m("/", "/"));
        assert!(m("/v1/file*", "/v1/file"));
        assert!(m("/v1/file*", "/v1/file.txt"));
        assert!(!m("/v1/file*", "/v1/fil"));
        assert!(!m("/v1/file*", "/v1/file/x"));
        assert!(m("/v1/users", "/v1/users?x=1"));
        assert!(PathPattern::parse("/a/**/b").is_err());
        assert!(PathPattern::parse("/a/f*o").is_err());
        assert!(PathPattern::parse("a").is_err());
        assert!(!PathPattern::lenient("/a/**/b").matches("/a/x/b"));
    }

    #[test]
    fn ignoring_case_folds_the_literal_text_only() {
        let p = |s: &str| PathPattern::parse(s).unwrap();
        let hooks = p("/repos/*/*/hooks/**");
        assert!(hooks.matches_ignore_case("/repos/O/R/HOOKS/1"));
        assert!(hooks.matches_ignore_case("/repos/o/r/hOoKs"));
        assert!(!hooks.matches("/repos/o/r/HOOKS"));
        assert!(!hooks.matches_ignore_case("/repos/o/r/hook"));
        assert!(p("/a/b*").matches_ignore_case("/a/BCD"));
        assert!(!p("/a/b*").matches_ignore_case("/a/cb"));
        assert!(p("/a/*").matches_ignore_case("/a/X"));
        assert!(!p("/a/*").matches_ignore_case("/A"));
    }

    #[test]
    fn one_pattern_covers_and_overlaps_another() {
        let p = |s: &str| PathPattern::parse(s).unwrap();
        for (wide, narrow) in [
            ("/api/**", "/api/v4/**"),
            ("/api/**", "/api"),
            ("/a/*", "/a/b"),
            ("/a/*", "/a/b*"),
            ("/a/b*", "/a/bc"),
            ("/a/b*", "/a/bc*"),
            ("/**", "/a/*/c"),
        ] {
            assert!(p(wide).covers(&p(narrow)), "{wide} covers {narrow}");
            assert!(!p(narrow).covers(&p(wide)), "{narrow} covers {wide}");
            assert!(p(wide).overlaps(&p(narrow)) && p(narrow).overlaps(&p(wide)));
        }
        assert!(p("/a/b").covers(&p("/a/b/")));
        assert!(!p("/a/*").covers(&p("/a//")));
        for (a, b) in [
            ("/a", "/b"),
            ("/a/*", "/a"),
            ("/a/b*", "/a/c*"),
            ("/a/*/x", "/a/b/y"),
        ] {
            assert!(!p(a).overlaps(&p(b)), "{a} overlaps {b}");
            assert!(!p(a).covers(&p(b)), "{a} covers {b}");
        }
        assert!(p("/a/*/x").overlaps(&p("/a/b/*")));
    }

    #[test]
    fn a_number_segment_takes_digits_only() {
        let p = |s: &str| PathPattern::parse(s).unwrap();
        let n = p("/a/*/issues/*").with_numbers(&[4]);
        for ok in [
            "/a/42/issues/1",
            "/a/x/issues/0",
            "/a/x/issues/100",
            "/a/x/issues/1/",
        ] {
            assert!(n.matches(ok), "{ok}");
        }
        for bad in [
            "/a/42/issues/007",
            "/a/42/issues/00",
            "/a/42/issues/01",
            "/a/42/issues/1.json",
            "/a/42/issues/1%2Ejson",
            "/a/42/issues/-1",
            "/a/42/issues/+1",
            "/a/42/issues/1x",
            "/a/42/issues/\u{661}",
            "/a/42/issues/",
            "/a/42/issues",
        ] {
            assert!(!n.matches(bad), "{bad}");
        }
        assert_eq!(n.as_str(), "/a/*/issues/{n}");
        // The `*` pattern takes all a number does, never the other way round.
        let any = p("/a/*/issues/*");
        assert!(any.covers(&n) && !n.covers(&any) && n.covers(&n.clone()));
        assert!(n.covers(&p("/a/*/issues/12")) && !n.covers(&p("/a/*/issues/12*")));
        assert!(!n.covers(&p("/a/*/issues/1.json")));
        assert!(n.overlaps(&any) && n.overlaps(&p("/a/*/issues/1*")));
        assert!(!n.covers(&p("/a/*/issues/07")) && !n.overlaps(&p("/a/*/issues/07")));
        assert!(n.overlaps(&p("/a/*/issues/0*")) && !n.overlaps(&p("/a/*/issues/00*")));
        assert!(!n.overlaps(&p("/a/*/issues/x*")) && !n.overlaps(&p("/a/*/issues/latest")));
        // A position that is no `*` segment makes a pattern that matches nothing.
        for position in [0, 1, 5] {
            let bad = p("/a/*/issues/*").with_numbers(&[position]);
            assert!(
                !bad.is_valid() && !bad.matches("/a/1/issues/1"),
                "{position}"
            );
        }
        assert!(!p("/a/**").with_numbers(&[2]).is_valid());
        assert_eq!(any.clone().with_numbers(&[]), any);
    }

    proptest! {
        #[test]
        fn numbers_agree_with_matching(
            a in "(/(0|1|a|\\*|0\\*|1\\*)){0,3}(/\\*\\*)?",
            at in 1u8..4,
            path in "(/(0|01|1|12|a|1a|)){0,4}",
        ) {
            let wide = PathPattern::lenient(&a);
            let narrow = wide.clone().with_numbers(&[at]);
            if narrow.matches(&path) {
                prop_assert!(wide.matches(&path));
                prop_assert!(wide.covers(&narrow));
                prop_assert!(wide.overlaps(&narrow));
            }
        }

        /// Whatever a covering pattern's partner matches, it matches too.
        #[test]
        fn covers_agrees_with_matching(
            a in "(/(a|ab|\\*|a\\*)){0,3}(/\\*\\*)?",
            b in "(/(a|ab|\\*|a\\*)){0,3}(/\\*\\*)?",
            path in "(/(a|ab|b|)){0,4}",
        ) {
            let (a, b) = (PathPattern::lenient(&a), PathPattern::lenient(&b));
            if a.covers(&b) && b.matches(&path) {
                prop_assert!(a.matches(&path));
            }
            if a.matches(&path) && b.matches(&path) {
                prop_assert!(a.overlaps(&b));
            }
        }

        #[test]
        fn never_panics(pat in ".{0,40}", path in ".{0,60}") {
            let _ = PathPattern::lenient(&pat).matches(&path);
        }

        #[test]
        fn literal_matches_itself(segs in proptest::collection::vec("[a-z0-9]{1,6}", 0..5)) {
            let p = format!("/{}", segs.join("/"));
            prop_assert!(PathPattern::parse(&p).unwrap().matches(&p));
            let all = PathPattern::parse("/**").unwrap();
            prop_assert!(all.matches(&p));
        }
    }
}
