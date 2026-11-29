//! (P6-FRIC-1A, C-1193, SEC-181 (2)) The three texts of a report, as they are stored: one line,
//! credentials masked, within their length.

use crate::domains::timeline::computer;
use aurora_core::sanitize;

/// A raw argument longer than this many times its limit is refused before it is looked at.
const RAW_FACTOR: usize = 20;

/// One line, secrets redacted, then 1..=`max` characters. `Err` says what is wrong, without the
/// text.
pub fn clean(raw: &str, max: usize) -> Result<String, &'static str> {
    if raw.chars().count() > max.saturating_mul(RAW_FACTOR) {
        return Err("is too long");
    }
    let line = sanitize::one_line(raw, usize::MAX);
    // The command-line masks (`Authorization:`, `key=value`, flags, URL user information,
    // Aurora tokens) ...
    let masked = sanitize::reason(&line, usize::MAX);
    // ... and the timeline's credential shapes (token prefixes, long random strings), word by
    // word. A path is judged segment by segment, so that a URL path stays readable.
    let out = masked
        .split(' ')
        .map(|word| {
            word.split('/')
                .map(computer::redact_segment)
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect::<Vec<_>>()
        .join(" ");
    if out.is_empty() {
        return Err("must not be empty");
    }
    if out.chars().count() > max {
        return Err("is too long");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_go_and_paths_stay() {
        let out = clean(
            "token ghp_abcdefghij0123456789 at /rest/api/2/search\n\nthen eyJhbGciOiJIUzI1NiJ9.abc",
            400,
        )
        .unwrap_or_default();
        assert!(
            !out.contains("ghp_abc") && !out.contains("eyJhbGci"),
            "{out}"
        );
        assert!(out.contains("/rest/api/2/search"), "{out}");
        assert!(!out.contains('\n'), "{out}");
    }

    #[test]
    fn the_length_is_checked_after_cleaning() {
        assert_eq!(clean(" \n\t ", 10), Err("must not be empty"));
        assert_eq!(clean(&"a".repeat(11), 10), Err("is too long"));
        assert!(clean(&format!("a{}b", " ".repeat(30)), 10).is_ok());
        assert_eq!(clean(&"a".repeat(1000), 10), Err("is too long"));
    }
}
