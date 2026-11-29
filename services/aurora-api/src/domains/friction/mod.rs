//! (phase 6, P6-FRIC-1A, `24 §10c`, C-1193..C-1198, SEC-181) Tool problems: what a hosted agent
//! reports about a tool it struggled with, grouped into issues that administrators read.
//!
//! * [`target`]: the one resolver of what a report is about (only what the agent can use).
//! * [`evidence`], [`fingerprint`], [`issue`], [`text`]: filing.
//! * [`visibility`]: every read; who sees what is decided there and nowhere else.
//!
//! No report text ever reaches an agent: the filing answers with its own status, the issue's ref
//! and a count.

pub mod dto;
pub mod evidence;
pub mod fingerprint;
pub mod issue;
mod routes;
pub mod target;
pub mod text;
pub mod visibility;

pub use routes::router;

/// A web address as it is shown to people: no user information, query or fragment.
pub(crate) fn public_url(raw: &str) -> String {
    let Ok(mut u) = url::Url::parse(raw) else {
        return raw.to_owned();
    };
    if u.set_username("").is_err() || u.set_password(None).is_err() {
        return raw.to_owned();
    }
    u.set_query(None);
    u.set_fragment(None);
    u.to_string()
}

#[cfg(test)]
mod tests {
    use super::public_url;

    #[test]
    fn a_shown_address_has_no_user_information_query_or_fragment() {
        assert_eq!(
            public_url("https://bob:pw@git.example/a/b?token=x#y"),
            "https://git.example/a/b"
        );
        assert_eq!(
            public_url("https://git.example/acme/lib-skill"),
            "https://git.example/acme/lib-skill"
        );
    }
}
