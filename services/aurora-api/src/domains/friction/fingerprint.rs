//! (P6-FRIC-1A, C-1195, D-472(e), D-527(d)) The deterministic fingerprint reports are grouped by,
//! and the automatic title of the issue it opens. Both are built from structured fields only.

use super::target::{Kind, ResolvedTarget};
use aurora_core::{limits, sanitize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// SHA-256 (hex) of the canonical line.
    pub hash: String,
    /// The version's semver major for packages and Aurora; empty for a library skill.
    pub major: String,
}

fn major_of(kind: Kind, version: &str) -> String {
    if kind == Kind::LibrarySkill {
        return String::new();
    }
    version
        .trim_start_matches('v')
        .split(['.', '-', '+'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

pub fn of(t: &ResolvedTarget, category: &str, signal: &str) -> Fingerprint {
    let major = major_of(t.kind, &t.version);
    let line = [
        t.kind.as_str(),
        &t.target,
        &t.maintainer,
        &major,
        category,
        signal,
    ]
    .join("\n");
    Fingerprint {
        hash: hex::encode(Sha256::digest(line.as_bytes())),
        major,
    }
}

/// (P6-FRIC-2, C-1204) The fingerprint's parts without the category, hashed: what links a
/// failed-call count to an issue of the same target and signal. The SQL twin over a
/// `friction_fingerprints` row is `repo::friction_signals`' `ROUTE_PREFIX`.
pub fn prefix(kind: Kind, target: &str, maintainer: &str, version: &str, signal: &str) -> String {
    let major = major_of(kind, version);
    let line = [kind.as_str(), target, maintainer, &major, signal].join("\n");
    hex::encode(Sha256::digest(line.as_bytes()))
}

fn category_words(category: &str) -> String {
    category.replace('_', " ")
}

/// `<target> — <category in words> (<signal>)`; the signal part is left out for `none`.
pub fn title(target: &str, category: &str, signal: &str) -> String {
    let mut out = format!("{target} \u{2014} {}", category_words(category));
    if signal != "none" {
        out.push_str(&format!(" ({signal})"));
    }
    sanitize::one_line(&out, limits::FRICTION_TITLE_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::friction::target::EvidenceOf;

    fn target(kind: Kind, version: &str) -> ResolvedTarget {
        ResolvedTarget {
            kind,
            target: "demo-app/search_things".into(),
            maintainer: "aurora".into(),
            version: version.into(),
            version_at: None,
            package_id: None,
            library_id: None,
            evidence: EvidenceOf::Nothing,
        }
    }

    #[test]
    fn only_the_major_version_signal_category_and_names_tell_issues_apart() {
        let fp = |v: &str, c: &str, s: &str| of(&target(Kind::AppOperation, v), c, s);
        let base = fp("1.2.3", "error_unclear", "http_400");
        assert_eq!(base, fp("1.9.0", "error_unclear", "http_400"));
        for other in [
            fp("2.0.0", "error_unclear", "http_400"),
            fp("1.2.3", "limits", "http_400"),
            fp("1.2.3", "error_unclear", "none"),
        ] {
            assert_ne!(base.hash, other.hash);
        }
        let lib = |v: &str| of(&target(Kind::LibrarySkill, v), "other", "none");
        assert_eq!(lib("aaaa"), lib("bbbb"));
    }

    #[test]
    fn the_title_names_the_target_the_category_and_the_signal() {
        assert_eq!(
            title("demo-app/search_things", "error_unclear", "http_400"),
            "demo-app/search_things \u{2014} error unclear (http_400)"
        );
        assert_eq!(
            title("sandbox", "docs_missing", "none"),
            "sandbox \u{2014} docs missing"
        );
    }
}
