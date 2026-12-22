//! What a failed turn says in chat (C-1285, `13 §5.2`): one sentence per error code, and, in a
//! direct message only, the provider's own message as sanitized data (SEC-212).
//!
//! A new turn error code needs a sentence here **and** in the dashboard's `ERROR_COPY`
//! (`10 §Turn lifecycle`).

use aurora_core::sanitize;

/// Maximum characters of the provider's message shown in a direct message.
const DETAILS_MAX: usize = 200;

const GENERIC: &str = "Something went wrong while working on that.";

/// The sentence for `code`; an unknown code gets [`GENERIC`]. `agent` is the agent's name,
/// already a label.
fn sentence(code: &str, agent: &str) -> String {
    let s = match code {
        "provider_auth" => "The AI provider rejected the API key this agent uses.",
        "provider_quota" => "The AI key this agent uses has run out of credit or quota.",
        "no_model_key" => "This agent has no usable AI key.",
        "no_default_model" => "This agent has an AI key, but Aurora could not pick a model for it.",
        "provider_rate_limited" => {
            "The AI provider is limiting requests right now. Try again in a few minutes."
        }
        "provider_overloaded" => {
            "The AI provider is overloaded right now. Try again in a few minutes."
        }
        "provider_refusal" => "The AI provider refused to answer this request.",
        "model_connection_unavailable" => {
            return format!(
                "{agent}'s computer couldn't reach its AI models. Restart the computer."
            );
        }
        "turn_stalled" => "The agent stopped making progress.",
        "time_limit" => "The agent ran out of time on this.",
        "never_started" => "The agent's computer did not start on this. Send your message again.",
        "agent_restarted" => {
            "The agent's computer restarted while working. Send your message again."
        }
        "harness_unavailable" => "No computer that can run this agent is available right now.",
        "sandbox_failed" | "start_failed" | "agent_start_failed" => {
            "The agent's computer failed to start."
        }
        "sandbox_start_failed" => "The agent's computer did not start in time.",
        "supervisor_unreachable" => "The agent's computer started but could not reach Aurora.",
        "supervisor_boot_failed" => {
            "The agent's computer started but its agent runtime did not boot."
        }
        "runner_unavailable" => "No runner is connected, so the agent's computer cannot start.",
        "pod_refused" => "The cluster refused to create the agent's computer.",
        "pod_failed" => "The agent's computer ended while it was starting.",
        "home_volume_unbound" => "The agent's computer's home volume could not be attached.",
        "image_unavailable" => "The agent's computer's image could not be pulled.",
        "at_capacity" => {
            "The cluster has no room to start the agent's computer right now. Try again in a few minutes."
        }
        "harness_unsupported" => {
            "The agent's computer image does not support this agent's harness."
        }
        _ => GENERIC,
    };
    s.to_owned()
}

/// Who can fix a rejected or exhausted key, from the key's class (C-1100). Never its name.
fn who_fixes(key_class: Option<&str>) -> &'static str {
    match key_class {
        Some("workspace") => "Replace the key, then send your message again.",
        Some("organization" | "starter") => {
            "The key belongs to your organization: ask an administrator to replace it."
        }
        _ => "Ask whoever manages its AI key to check it.",
    }
}

/// Codes whose stored message is the provider's or the harness's own words.
fn has_provider_message(code: &str) -> bool {
    matches!(
        code,
        "provider_auth"
            | "provider_quota"
            | "provider_rate_limited"
            | "provider_overloaded"
            | "provider_refusal"
            | "harness_failed"
            | "gateway_refused"
    )
}

/// (SEC-212) The message as data: credentials masked, one line, ≤ 200 characters, no link,
/// mention or formatting left active.
fn details(message: &str) -> Option<String> {
    // Clamped last: a token cut short would no longer look like one.
    let masked = mask_tokens(&sanitize::reason(message, 2000));
    let shown = sanitize::one_line(&masked, DETAILS_MAX);
    (!shown.is_empty()).then(|| sanitize::markdown_inert(&shown, DETAILS_MAX))
}

/// Every run of 20 or more of `A-Z a-z 0-9 _ -` that holds a letter and a digit, as `***`: keys,
/// tokens and hashes of shapes `reason` does not know by name. Only for this line: other
/// reasons need their digests and pod names.
fn mask_tokens(s: &str) -> String {
    let in_run = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        let len = rest.find(|c| !in_run(c)).unwrap_or(rest.len());
        let (run, after) = rest.split_at(len);
        let secret = run.len() >= 20
            && run.bytes().any(|b| b.is_ascii_alphabetic())
            && run.bytes().any(|b| b.is_ascii_digit());
        out.push_str(if secret { "***" } else { run });
        let mut chars = after.chars();
        out.extend(chars.next());
        rest = chars.as_str();
    }
    out
}

pub(super) struct Failure<'a> {
    pub code: &'a str,
    pub message: Option<&'a str>,
    /// The agent's name, already a label.
    pub agent: &'a str,
    /// `workspace`, `starter`, `organization`, or unknown.
    pub key_class: Option<&'a str>,
    /// A one-to-one conversation with the person: only there is the provider's text shown.
    pub direct: bool,
    /// The workspace's AI keys page.
    pub keys_url: &'a str,
    /// The agent's page.
    pub agent_url: &'a str,
}

/// The whole line, one paragraph.
pub(super) fn text(f: &Failure<'_>) -> String {
    let mut out = sentence(f.code, f.agent);
    if matches!(f.code, "provider_auth" | "provider_quota") {
        out.push(' ');
        out.push_str(who_fixes(f.key_class));
    }
    let shown = (f.direct && has_provider_message(f.code))
        .then(|| f.message.and_then(details))
        .flatten();
    let mut sep = " ";
    if let Some(d) = shown {
        out.push_str(" Details: ");
        out.push_str(&d);
        sep = " · ";
    }
    let keys = f.direct
        && matches!(f.code, "provider_auth" | "provider_quota" | "no_model_key")
        && matches!(f.key_class, Some("workspace") | None);
    out.push_str(sep);
    if keys {
        out.push_str(&format!("[AI keys]({}) · ", f.keys_url));
    }
    out.push_str(&format!("[Open the conversation]({})", f.agent_url));
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const DOC: &str = include_str!("../../../../../docs/10-agents-conversations.md");

    /// The turn error codes the `10` table names, plus those of the dispatcher's sweeps.
    fn codes() -> Vec<String> {
        let mut out: Vec<String> = DOC
            .lines()
            .filter(|l| {
                l.starts_with("| Harness/provider terminal errors")
                    || l.starts_with("| (phase 4, FIX-025, D-158) Sandbox not ready")
                    || l.starts_with("| (phase 4, P4-HAR) No runner offers")
                    || l.starts_with("| (phase 6, P6-MODELMIX, D-528(d), C-1212)")
                    || l.starts_with("| `TURN_CEILING` reached")
            })
            .flat_map(|l| l.split('`').skip(1).step_by(2))
            .filter(|c| {
                c.starts_with(|ch: char| ch.is_ascii_lowercase())
                    && c.contains('_')
                    && c.chars().all(|ch| ch.is_ascii_lowercase() || ch == '_')
            })
            .map(str::to_owned)
            .collect();
        for c in [
            "no_model_key",
            "no_default_model",
            "turn_stalled",
            "never_started",
            "agent_restarted",
        ] {
            out.push(c.to_owned());
        }
        out
    }

    #[test]
    fn every_code_has_a_sentence() {
        let codes = codes();
        assert!(codes.len() > 15, "{codes:?}");
        for c in codes {
            if matches!(c.as_str(), "harness_failed" | "gateway_refused") {
                assert_eq!(sentence(&c, "Rex"), GENERIC);
            } else {
                assert_ne!(sentence(&c, "Rex"), GENERIC, "{c} has no sentence");
            }
        }
        assert_eq!(sentence("something_new", "Rex"), GENERIC);
    }

    /// (SEC-212) Credential shapes other than the ones `reason` knows by name. All made up.
    #[test]
    fn details_show_no_credential_of_any_shape() {
        let google = "AIzaSyD4mmyMadeUpValue0123456789abcdefg";
        let hash = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
        let tail = "TAILmadeup0123456789abcdef";
        let url = format!(
            "POST https://host.example/v1:streamGenerateContent?alt=sse&key={google} failed"
        );
        let broken = format!("key sk-ant-api03-madeup1234\n{tail} rejected");
        let hashed = format!("Invalid proxy token. Key Hash (Token) ={hash}");
        let cases: [(String, &str); 10] = [
            (format!("API key {google} not valid"), google),
            (
                "bad gsk_MadeUp0123456789abcdefGHIJ".into(),
                "MadeUp0123456789",
            ),
            (
                "bad xai-MadeUp0123456789abcdefGHIJ".into(),
                "MadeUp0123456789",
            ),
            (
                "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dBjftJeZ4CVPmB92K27uhbUJU1p1rwW1".into(),
                "eyJzdWIiOiIx",
            ),
            ("key AKIAMADEUP0123456789 denied".into(), "AKIAMADEUP0123456789"),
            ("Bearer: abcdef123456".into(), "abcdef123456"),
            (url, google),
            ("q api_key%3Dsk-ant-api03-madeupMADEUP1234".into(), "madeupMADEUP1234"),
            (broken, tail),
            (hashed, hash),
        ];
        for (message, secret) in cases {
            let d = details(&message).unwrap().replace('\\', "");
            assert!(!d.contains(secret), "{secret} in {d}");
        }
        let d = details("The model claude-sonnet-5-6 is overloaded, try again.")
            .unwrap()
            .replace('\\', "");
        assert_eq!(d, "The model claude-sonnet-5-6 is overloaded, try again.");
        let d = details("see irc://a ssh://b vnc://c").unwrap();
        assert!(!d.contains("://"), "{d}");
    }

    #[test]
    fn details_leave_nothing_active() {
        let d = details(
            "bad sk-ant-api03-abcdefgh1234 Bearer abc.def [x](http://evil.example) @here **b** a_b\nnext",
        )
        .unwrap();
        for leaked in ["abcdefgh1234", "abc.def", "@", "http://", "\n", "](http"] {
            assert!(!d.contains(leaked), "{leaked} in {d}");
        }
        assert!(d.contains("\\[x\\]"), "{d}");
        assert_eq!(details(" \n "), None);
    }
}
