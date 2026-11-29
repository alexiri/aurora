//! A condition on an object or array compares its text, and many receivers match member names
//! without case. The case a sender writes a name in must not decide: where it would, the
//! condition is unknown. A block then matches, a plain allow does not, and an allow that asks
//! for approval or limits the rate is in doubt: the evaluator takes the stricter of both
//! readings (`doubt.rs`).
#![allow(clippy::unwrap_used)]

use aurora_policy::rule::{Action, Condition, ConditionOn, ConditionOp, Match, Rule, Tri};
use aurora_policy::{RequestFacts, RequestIdentity};

fn facts(body: &str) -> RequestFacts {
    let mut facts: RequestFacts = serde_json::from_value(serde_json::json!({
        "host": "api.example.com", "port": 443, "path": "/x", "method": "POST",
        "identity": serde_json::to_value(RequestIdentity::default()).unwrap(),
    }))
    .unwrap();
    facts.body_prefix = body.as_bytes().to_vec();
    facts
}

fn condition(op: ConditionOp, pointer: &str, value: &str) -> Condition {
    Condition {
        on: ConditionOn::Body,
        op,
        value: value.to_owned(),
        json_pointer: Some(pointer.to_owned()),
    }
}

fn eval(op: ConditionOp, value: &str, body: &str) -> Tri {
    condition(op, "/target", value).eval(&facts(body))
}

/// Whether a block rule, a require-approval rule and a plain allow rule match.
fn rules_match(op: ConditionOp, value: &str, body: &str) -> [Match; 3] {
    [
        (Action::Block, false),
        (Action::Allow, true),
        (Action::Allow, false),
    ]
    .map(|(action, require_approval)| {
        let mut rule: Rule = serde_json::from_value(serde_json::json!({
            "action": action, "require_approval": require_approval,
        }))
        .unwrap();
        rule.conditions = vec![condition(op, "/target", value)];
        rule.conditions_match(&facts(body)).0
    })
}

/// Blocked; for approval, in doubt; never plainly allowed.
const DOUBT: [Match; 3] = [Match::Yes, Match::InDoubt, Match::No];

const FORCE: &str = r#""force":true"#;

#[test]
fn two_names_that_differ_only_in_case_in_the_compared_value_are_unknown() {
    for body in [
        r#"{"target":{"force":false,"Force":true}}"#,
        r#"{"target":{"Force":false,"force":true}}"#,
        r#"{"target":{"opts":{"force":false,"FORCE":true}}}"#,
        r#"{"target":[1,{"force":false,"Force":true}]}"#,
        "{\"target\":{\"skip\":false,\"\u{17f}kip\":true}}",
    ] {
        for op in [
            ConditionOp::Contains,
            ConditionOp::NotContains,
            ConditionOp::Equals,
        ] {
            assert_eq!(eval(op, FORCE, body), Tri::Unknown, "{op:?} {body}");
            assert_eq!(rules_match(op, FORCE, body), DOUBT, "{op:?} {body}");
        }
    }
}

#[test]
fn a_name_in_another_case_than_the_rules_never_passes_a_restrictive_rule() {
    for body in [
        r#"{"target":{"Force":true}}"#,
        r#"{"target":{"opts":{"FORCE":true}}}"#,
        r#"{"target":[{"a":1},{"fOrCe":true}]}"#,
        // An array as the compared value, its object nested twice.
        r#"{"target":[[{"Force":true}]]}"#,
    ] {
        assert_eq!(
            eval(ConditionOp::Contains, FORCE, body),
            Tri::Unknown,
            "{body}"
        );
        assert_eq!(
            rules_match(ConditionOp::Contains, FORCE, body),
            DOUBT,
            "{body}"
        );
        // "Block unless it says force": the dodge must not turn it into an allow either.
        assert_eq!(
            rules_match(ConditionOp::NotContains, FORCE, body),
            DOUBT,
            "{body}"
        );
    }
    let body = r#"{"target":{"Force":true}}"#;
    assert_eq!(
        eval(ConditionOp::Equals, r#"{"force":true}"#, body),
        Tri::Unknown
    );
}

/// A receiver that compares names in upper case reads the dotless i (U+0131) as `i`.
#[test]
fn the_dotless_i_is_another_case_of_i() {
    let value = r#""privileged":true"#;
    for body in [
        "{\"target\":{\"pr\u{131}v\u{131}leged\":true}}",
        "{\"target\":{\"privileged\":false,\"pr\u{131}vileged\":true}}",
    ] {
        assert_eq!(
            eval(ConditionOp::Contains, value, body),
            Tri::Unknown,
            "{body}"
        );
    }
    // On the way to the pointer too.
    let body = "{\"adm\u{131}n\":true}";
    let condition = condition(ConditionOp::Equals, "/admin", "true");
    assert_eq!(condition.eval(&facts(body)), Tri::Unknown);
}

#[test]
fn the_kelvin_sign_and_the_long_s_are_other_cases_of_k_and_s() {
    for (value, body) in [
        (r#""token":"x""#, "{\"target\":{\"to\u{212a}en\":\"x\"}}"),
        (r#""sudo":true"#, "{\"target\":{\"\u{17f}udo\":true}}"),
    ] {
        assert_eq!(
            eval(ConditionOp::Contains, value, body),
            Tri::Unknown,
            "{body}"
        );
        assert_eq!(
            rules_match(ConditionOp::Contains, value, body),
            DOUBT,
            "{body}"
        );
    }
}

/// A rule value need not be whole members: whatever part of a name it holds is read without case.
#[test]
fn a_fragment_of_a_name_is_read_without_case_too() {
    for value in ["force", r#"orce":tr"#, r#""force""#, "FORCE"] {
        let body = r#"{"target":{"Force":true}}"#;
        assert_eq!(
            rules_match(ConditionOp::Contains, value, body)[0],
            Match::Yes,
            "{value}"
        );
    }
}

/// The case of a name also decides where it sorts.
#[test]
fn another_case_cannot_reorder_members_past_a_rule() {
    let value = r#""branch":"main","force":true"#;
    let body = r#"{"target":{"Force":true,"branch":"main"}}"#;
    assert_eq!(eval(ConditionOp::Contains, value, body), Tri::Unknown);
    // A rule written against capitalised names, and a body that changes one of them.
    let value = r#""Zone":1,"alpha":2"#;
    let body = r#"{"target":{"ZONE":1,"alpha":2}}"#;
    assert_eq!(eval(ConditionOp::Contains, value, body), Tri::Unknown);
}

#[test]
fn a_rule_matches_the_spelling_it_names_as_before() {
    let body = r#"{"target":{"branch":"main","force":true}}"#;
    assert_eq!(eval(ConditionOp::Contains, FORCE, body), Tri::True);
    assert_eq!(eval(ConditionOp::NotContains, FORCE, body), Tri::False);
    assert_eq!(
        eval(
            ConditionOp::Equals,
            r#"{"branch":"main","force":true}"#,
            body
        ),
        Tri::True
    );
    assert_eq!(
        rules_match(ConditionOp::Contains, FORCE, body),
        [Match::Yes; 3]
    );
    // A rule that names a capitalised member still matches it.
    let body = r#"{"target":{"Force":true}}"#;
    assert_eq!(
        eval(ConditionOp::Contains, r#""Force":true"#, body),
        Tri::True
    );
    // What is not there in any case is not there.
    let body = r#"{"target":{"Force":false,"other":true}}"#;
    assert_eq!(eval(ConditionOp::Contains, FORCE, body), Tri::False);
    assert_eq!(eval(ConditionOp::NotContains, FORCE, body), Tri::True);
}

#[test]
fn string_values_keep_their_case() {
    for (value, body) in [
        (r#""mode":"force""#, r#"{"target":{"mode":"FORCE"}}"#),
        ("force", r#"{"target":{"mode":"Force"}}"#),
        ("force", r#"{"target":["Force"]}"#),
        // A string that spells a member is still a string.
        (FORCE, r#"{"target":{"note":"\"Force\":true"}}"#),
        // A scalar target is compared as it is written.
        ("force", r#"{"target":"Force"}"#),
    ] {
        assert_eq!(
            eval(ConditionOp::Contains, value, body),
            Tri::False,
            "{body}"
        );
        assert_eq!(
            eval(ConditionOp::NotContains, value, body),
            Tri::True,
            "{body}"
        );
    }
    assert_eq!(
        eval(ConditionOp::Equals, "main", r#"{"target":"Main"}"#),
        Tri::False
    );
}

/// A long rule value and a long body.
#[test]
fn a_long_rule_value_is_read_to_its_end() {
    let long = "n".repeat(200);
    let body = format!(
        r#"{{"target":{{"pad":"{}","{}":true}}}}"#,
        "x".repeat(5000),
        long.to_uppercase()
    );
    assert_eq!(
        eval(ConditionOp::Contains, &format!(r#""{long}":true"#), &body),
        Tri::Unknown
    );
    assert_eq!(
        eval(ConditionOp::Contains, &format!(r#""{long}":false"#), &body),
        Tri::False
    );
}
