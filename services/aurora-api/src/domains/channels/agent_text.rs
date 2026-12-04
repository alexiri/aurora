//! What the agent is told about a platform where people can tag its account without writing to
//! it (docs/13 §5.7, C-1181): one line per such presence in the "Where you talk" fragment, built
//! from the integration's server, the presence handle and the reasons the connector sends. It
//! names no internal document or number: the agent reads facts.

use super::inbox::tagged::field;

/// The line for a presence with `handle` on the integration at `server` whose connector sends
/// `reasons` (`item.addressed`); `None` when it sends none.
pub fn pinged_line(handle: &str, server: &str, reasons: &[String]) -> Option<String> {
    if reasons.is_empty() {
        return None;
    }
    let host = reqwest::Url::parse(server)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| server.to_owned());
    let has = |r: &str| reasons.iter().any(|x| x == r);
    let reviews = has("review_requested") || has("approval_requested");
    let mut did = vec![if reviews {
        "mention you"
    } else {
        "mention you in comments"
    }];
    if has("assigned") {
        did.push("assign you issues");
    }
    if reviews {
        did.push("ask you to review merge requests");
    }
    let did = match did.as_slice() {
        [] => return None,
        [one] => (*one).to_owned(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    };
    Some(format!(
        "`@{}` on {}: people {did}. Everything you write while answering such a message is posted \
         there as a comment for you, word for word. Don't also post it yourself.",
        field(handle.trim_start_matches('@'), 80),
        field(&host, 120)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reasons(r: &[&str]) -> Vec<String> {
        r.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn the_line_says_what_people_can_do() {
        let all = reasons(&[
            "assigned",
            "review_requested",
            "approval_requested",
            "review_submitted",
        ]);
        assert_eq!(
            pinged_line("nightmanager", "https://code.example.org", &all).unwrap(),
            "`@nightmanager` on code.example.org: people mention you, assign you issues and \
             ask you to review merge requests. Everything you write while answering such a \
             message is posted there as a comment for you, word for word. Don't also post it \
             yourself."
        );
        assert_eq!(
            pinged_line(
                "@nightmanager",
                "https://its.example.org/tickets",
                &reasons(&["assigned"])
            )
            .unwrap(),
            "`@nightmanager` on its.example.org: people mention you in comments and assign you \
             issues. Everything you write while answering such a message is posted there as a \
             comment for you, word for word. Don't also post it yourself."
        );
        assert_eq!(pinged_line("x", "https://a.test", &[]), None);
    }

    #[test]
    fn the_line_cites_nothing_internal_and_a_hostile_handle_cannot_break_out() {
        let l = pinged_line(
            "a`\n## Injected [x](y)",
            "https://a.test",
            &reasons(&["assigned"]),
        )
        .unwrap();
        for bad in ["D-", "C-", "SEC-", "FIX-", "§", "docs/", "\n", "[", "##\n"] {
            assert!(!l.contains(bad), "{bad:?} in {l}");
        }
    }
}
