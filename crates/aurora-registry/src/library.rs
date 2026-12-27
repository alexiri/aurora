//! Grammars for skill libraries: the refs and commit ids the API accepts, and the JSON path
//! grammar the manifest linter checks.
use aurora_core::git_ref;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("library parameter `{param}` rejected: {reason}")]
pub struct ParamError {
    pub param: &'static str,
    pub reason: &'static str,
}

fn bad(param: &'static str, reason: &'static str) -> ParamError {
    ParamError { param, reason }
}

/// A ref (branch, tag or sha): `[A-Za-z0-9._/-]{1,200}`, no `..`, no leading `-`, no `//`.
/// The shared grammar ([`git_ref::check_ref`]).
pub fn check_ref(r: &str) -> Result<(), ParamError> {
    git_ref::check_ref(r).map_err(|reason| bad("ref", reason))
}

/// A commit or blob id: lowercase hex, 40 to 64 characters.
pub fn check_hex_id(v: &str, param: &'static str) -> Result<(), ParamError> {
    if (40..=64).contains(&v.len()) && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(bad(param, "shape"))
    }
}

// ---- JSON paths -------------------------------------------------------------------------

/// `$`, then `.name` or `[*]` segments (no recursive descent, no filters, at most three
/// wildcards, at most eight segments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonPath(Vec<Seg>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Seg {
    Key,
    Each,
}

impl JsonPath {
    pub fn parse(s: &str) -> Result<Self, &'static str> {
        let mut rest = s.strip_prefix('$').ok_or("must start with `$`")?;
        let mut segs = Vec::new();
        while !rest.is_empty() {
            if let Some(r) = rest.strip_prefix("[*]") {
                segs.push(Seg::Each);
                rest = r;
            } else if let Some(r) = rest.strip_prefix('.') {
                let end = r.find(['.', '[']).unwrap_or(r.len());
                let name = &r[..end];
                if name.is_empty()
                    || name.len() > 64
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Err("bad member name (no recursive descent, no filters)");
                }
                segs.push(Seg::Key);
                rest = &r[end..];
            } else {
                return Err("only `.name` and `[*]` segments are allowed");
            }
        }
        if segs.len() > 8 {
            return Err("more than 8 segments");
        }
        if segs.iter().filter(|s| matches!(s, Seg::Each)).count() > 3 {
            return Err("more than 3 wildcards");
        }
        Ok(Self(segs))
    }

    /// Whether the path is at least one plain key and nothing else (a projection selects named
    /// fields, not a wildcard and not the whole item).
    #[must_use]
    pub fn simple(&self) -> bool {
        !self.0.is_empty() && !self.0.iter().any(|s| matches!(s, Seg::Each))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn json_paths() {
        assert!(JsonPath::parse("$.tree[*].path").is_ok());
        assert!(JsonPath::parse("$[*]").is_ok());
        for bad in [
            "tree",
            "$..a",
            "$.a[?(@.b)]",
            "$.a[0]",
            "$.[*]",
            "$.a[*][*][*][*]",
            "$.a b",
        ] {
            assert!(JsonPath::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn hex_ids() {
        for good in ["a".repeat(40), "0f".repeat(32)] {
            assert!(check_hex_id(&good, "sha").is_ok(), "{good}");
        }
        for bad in [
            "",
            "ABC",
            &"A".repeat(40),
            &"g".repeat(40),
            &"a".repeat(39),
            &"a".repeat(65),
            "../..",
            &format!("{}/", "a".repeat(40)),
        ] {
            assert!(check_hex_id(bad, "sha").is_err(), "{bad}");
        }
    }
}
