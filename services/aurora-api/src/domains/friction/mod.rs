//! (phase 6, P6-FRIC-1A, `24 §10c`, C-1193..C-1198, SEC-181) Tool problems: what a hosted agent
//! reports about a tool it struggled with, grouped into issues that administrators read.
//!
//! * [`target`]: the one resolver of what a report is about (only what the agent can use).
//! * [`evidence`], [`fingerprint`], [`issue`], [`text`]: filing.
//! * [`visibility`]: every read; who sees what is decided there and nowhere else.
//! * [`triage`] (each dashboard's states, the automatic returns, bulk and Undo), [`manage`] (the
//!   instance's edit, merge, split and delete), [`history`].
//! * [`export`] (the pure Copy feedback text) and [`export_load`] (what it is made of).
//! * [`signals`]: the daily counts of the calls that failed, reported or not (no text).
//!
//! No report text ever reaches an agent: the filing answers with its own status, the issue's ref
//! and a count.

pub mod dto;
pub mod evidence;
pub mod export;
pub mod export_load;
pub mod fingerprint;
pub mod history;
pub mod issue;
pub mod manage;
mod routes;
pub mod signals;
pub mod target;
pub mod text;
pub mod triage;
pub mod visibility;

pub use routes::router;

/// A web address as it is shown to people: no user information, query or fragment. `None` for
/// text that can't be taken apart that way: it may hold any of them, so none of it is shown.
pub(crate) fn public_url(raw: &str) -> Option<String> {
    let mut u = url::Url::parse(raw).ok()?;
    u.set_username("").ok()?;
    u.set_password(None).ok()?;
    u.set_query(None);
    u.set_fragment(None);
    Some(u.to_string())
}

#[cfg(test)]
mod tests {
    use super::public_url;

    /// What can't be taken apart can't be stripped, so none of it is shown.
    #[test]
    fn text_that_is_not_a_web_address_is_not_shown_at_all() {
        for raw in [
            "bob:hunter2@git.example/a/b",
            "git@git.example:acme/b?token=hunter2",
            "//bob:hunter2@git.example/a",
            "see https://bob:hunter2@git.example/a",
            "mailto:bob:hunter2@git.example",
            "https://bob:hunter2@[broken/a",
        ] {
            let shown = format!("{:?}", public_url(raw));
            assert!(!shown.contains("hunter2"), "{raw}: {shown}");
        }
    }

    #[test]
    fn a_shown_address_has_no_user_information_query_or_fragment() {
        assert_eq!(
            public_url("https://bob:pw@git.example/a/b?token=x#y").as_deref(),
            Some("https://git.example/a/b")
        );
        assert_eq!(
            public_url("https://git.example/acme/lib-skill").as_deref(),
            Some("https://git.example/acme/lib-skill")
        );
    }
}
