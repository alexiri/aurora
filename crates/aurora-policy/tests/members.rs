//! A value that names several members of an object is found in its text only while they stand
//! next to each other, in the order the value writes them: a sender puts another member between
//! them. Where the text misses but the object does hold what the value names, the condition is
//! unknown (a block matches, an approval rule is in doubt, a plain allow does not). A hit in the
//! text decides as before.
#![allow(clippy::unwrap_used)]

use aurora_policy::members::unreadable_fields;
use aurora_policy::rule::{Action, Condition, ConditionOn, ConditionOp, Match, Rule, Tri};
use aurora_policy::{RequestFacts, RequestIdentity};

use ConditionOp::{Contains, Equals, NotContains};

fn facts(body: &str) -> RequestFacts {
    let mut facts: RequestFacts = serde_json::from_value(serde_json::json!({
        "host": "api.example.com", "port": 443, "path": "/x", "method": "POST",
        "identity": serde_json::to_value(RequestIdentity::default()).unwrap(),
    }))
    .unwrap();
    facts.body_prefix = body.as_bytes().to_vec();
    facts
}

fn condition(op: ConditionOp, value: &str) -> Condition {
    Condition {
        on: ConditionOn::Body,
        op,
        value: value.to_owned(),
        json_pointer: Some("/target".to_owned()),
    }
}

/// The condition on `/target`, whose text is `target`.
fn eval(op: ConditionOp, value: &str, target: &str) -> Tri {
    condition(op, value).eval(&facts(&format!(r#"{{"target":{target}}}"#)))
}

/// Whether a block rule, a require-approval rule and a plain allow rule match.
fn rules_match(op: ConditionOp, value: &str, target: &str) -> [Match; 3] {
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
        rule.conditions = vec![condition(op, value)];
        rule.conditions_match(&facts(&format!(r#"{{"target":{target}}}"#)))
            .0
    })
}

/// Blocked; for approval, in doubt; never plainly allowed.
const DOUBT: [Match; 3] = [Match::Yes, Match::InDoubt, Match::No];

const TWO: &str = r#""Force":true,"branch":"main""#;
const BRACED: &str = r#"{"force":true,"branch":"main"}"#;

#[test]
fn a_member_put_between_the_named_ones_does_not_dodge_the_rule() {
    let target = r#"{"Force":true,"G":0,"branch":"main"}"#;
    for value in [TWO.to_owned(), format!("{{{TWO}}}")] {
        for op in [Contains, NotContains] {
            assert_eq!(eval(op, &value, target), Tri::Unknown, "{op:?} {value}");
            assert_eq!(rules_match(op, &value, target), DOUBT, "{op:?} {value}");
        }
    }
}

#[test]
fn members_in_another_order_or_case_are_doubt() {
    // The compared text sorts `branch` before `force`, so a value written the other way round
    // is never found in it.
    let target = r#"{"force":true,"branch":"main"}"#;
    let value = r#""force":true,"branch":"main""#;
    for op in [Contains, NotContains] {
        assert_eq!(rules_match(op, value, target), DOUBT, "{op:?}");
    }
    assert_eq!(
        eval(
            Contains,
            value,
            r#"{"BRANCH":"main","a":1,"FORCE":true,"z":2}"#
        ),
        Tri::Unknown
    );
}

#[test]
fn equals_means_exactly_those_members() {
    for value in [BRACED, r#""force":true,"branch":"main""#] {
        let same = r#"{"branch":"main","force":true}"#;
        assert_eq!(eval(Equals, value, same), Tri::Unknown, "{value}");
        assert_eq!(rules_match(Equals, value, same), DOUBT, "{value}");
        for other in [
            r#"{"branch":"main","force":true,"x":1}"#,
            r#"{"branch":"main"}"#,
            r#"{"branch":"main","force":false}"#,
            r#"{"branch":"main","forced":true}"#,
        ] {
            assert_eq!(eval(Equals, value, other), Tri::False, "{value} {other}");
        }
    }
}

#[test]
fn a_member_that_is_missing_or_has_another_value_is_not_matched() {
    for target in [
        r#"{"Force":false,"G":0,"branch":"main"}"#,
        r#"{"Force":"true","G":0,"branch":"main"}"#,
        r#"{"Force":true,"G":0,"branch":"Main"}"#,
        r#"{"Force":true,"G":0}"#,
        // One object has to hold them all.
        r#"{"opts":{"Force":true},"branch":"main"}"#,
        r#"[{"Force":true},{"branch":"main"}]"#,
    ] {
        assert_eq!(eval(Contains, TWO, target), Tri::False, "{target}");
        assert_eq!(eval(NotContains, TWO, target), Tri::True, "{target}");
    }
}

#[test]
fn member_values_compare_as_json_values() {
    let value = r#""opts": {"B": 2, "a": [1, "x"]}, "n": 1.50, "m": 3.0"#;
    let hit = r#"{"m":3,"n":1.5,"other":0,"opts":{"A":[1,"x"],"b":2}}"#;
    assert_eq!(eval(Contains, value, hit), Tri::Unknown);
    for miss in [
        r#"{"m":3,"n":1.5,"opts":{"a":["x",1],"b":2}}"#,
        r#"{"m":3,"n":1.5,"opts":{"a":[1,"x"]}}"#,
        r#"{"m":3,"n":1.5,"opts":{"a":[1,"X"],"b":2}}"#,
        r#"{"m":3,"n":1.5,"opts":{"a":[1],"b":2}}"#,
        r#"{"m":4,"n":1.5,"opts":{"a":[1,"x"],"b":2}}"#,
        r#"{"m":3,"n":1.5,"opts":{"a":[1,"x"],"b":3}}"#,
    ] {
        assert_eq!(eval(Contains, value, miss), Tri::False, "{miss}");
    }
    // Two whole numbers too large for a float to tell apart.
    let big = r#""a":9007199254740993,"b":1"#;
    assert_eq!(
        eval(Contains, big, r#"{"a":9007199254740992,"x":0,"b":1}"#),
        Tri::False
    );
}

/// The actions of a commit are objects in an array, and a pointer can name only one of them by
/// its place, which the sender chooses.
#[test]
fn members_are_looked_for_in_every_object_within_the_compared_value() {
    let value = r#""action":"delete","file_path":".gitlab-ci.yml""#;
    let delete = r#"{"action":"delete","content":"","file_path":".gitlab-ci.yml"}"#;
    for target in [
        format!("[{delete}]"),
        format!(r#"[{{"action":"create","file_path":"a"}},{delete}]"#),
        format!(r#"{{"commit":{{"actions":[[{delete}]]}}}}"#),
    ] {
        for value in [value.to_owned(), format!("{{{value}}}")] {
            for op in [Contains, NotContains] {
                assert_eq!(
                    rules_match(op, &value, &target),
                    DOUBT,
                    "{op:?} {value} {target}"
                );
            }
            // `equals` is about the compared value itself.
            assert_eq!(eval(Equals, &value, &target), Tri::False, "{target}");
        }
    }
    for target in [
        r#"{"x":{"Force":true,"G":0,"branch":"main"}}"#,
        r#"[{"Force":true,"G":0,"branch":"main"}]"#,
    ] {
        assert_eq!(rules_match(Contains, TWO, target), DOUBT, "{target}");
        assert_eq!(eval(Equals, TWO, target), Tri::False, "{target}");
    }
    assert_eq!(
        eval(Contains, r#"{"force":true}"#, r#"[1,{"force":true,"z":1}]"#),
        Tri::Unknown
    );
}

/// An object that is a named member's value is no more dodged by another member than the
/// compared one is.
#[test]
fn an_object_given_as_a_members_value_may_hold_more_under_contains() {
    let value = r#""opts":{"a":1,"list":[{"b":2}]},"x":2"#;
    for target in [
        r#"{"opts":{"a":1,"c":0,"list":[{"b":2}]},"x":2}"#,
        r#"{"x":2,"y":0,"opts":{"list":[{"a":0,"B":2}],"A":1}}"#,
        r#"[{"opts":{"a":1,"list":[{"b":2,"c":3}]},"x":2}]"#,
    ] {
        for op in [Contains, NotContains] {
            assert_eq!(rules_match(op, value, target), DOUBT, "{op:?} {target}");
        }
        assert_eq!(eval(Equals, value, target), Tri::False, "{target}");
    }
    // An array has the elements the value writes, no more.
    for target in [
        r#"{"opts":{"a":1,"c":0,"list":[{"b":2},1]},"x":2}"#,
        r#"{"opts":{"a":1,"c":0,"list":[{"b":3}]},"x":2}"#,
    ] {
        assert_eq!(eval(Contains, value, target), Tri::False, "{target}");
    }
    // `equals` asks for exactly the members, at every depth.
    let equals = r#""opts":{"a":1},"x":2"#;
    assert_eq!(
        eval(Equals, equals, r#"{"x":2,"opts":{"a":1}}"#),
        Tri::Unknown
    );
    assert_eq!(
        eval(Equals, equals, r#"{"x":2,"opts":{"a":1,"c":0}}"#),
        Tri::False
    );
}

/// A braced value of one member is dodged the same way: its text ends in `}`.
#[test]
fn a_braced_value_of_one_member_is_not_dodged_by_another_member() {
    let value = r#"{"force":true}"#;
    let target = r#"{"force":true,"z":1}"#;
    for op in [Contains, NotContains] {
        assert_eq!(rules_match(op, value, target), DOUBT, "{op:?}");
    }
    assert_eq!(eval(Equals, value, target), Tri::False);
    for op in [Contains, Equals] {
        assert_eq!(eval(op, value, r#"{"force":true}"#), Tri::True);
    }
    assert_eq!(
        eval(Contains, value, r#"{"force":false,"z":1}"#),
        Tri::False
    );
}

#[test]
fn a_bare_value_of_one_member_decides_as_before() {
    for (value, target, want) in [
        (r#""force":true"#, r#"{"a":1,"force":true,"z":2}"#, true),
        (r#""force":true"#, r#"{"opts":{"force":true,"z":2}}"#, true),
        (r#""force":true"#, r#"{"force":false}"#, false),
        // Text, as before: `1` starts `10`, and a space is a character.
        (r#""n":1"#, r#"{"n":10}"#, true),
        (r#""force": true"#, r#"{"force":true,"z":2}"#, false),
        (r#""n":1.50"#, r#"{"n":1.5}"#, false),
        (r#""o":{"b":1,"a":2}"#, r#"{"o":{"a":2,"b":1}}"#, false),
        (r#""force":true"#, r#"{"opts":[{"force":false}]}"#, false),
    ] {
        let (contains, not) = if want {
            (Tri::True, Tri::False)
        } else {
            (Tri::False, Tri::True)
        };
        assert_eq!(eval(Contains, value, target), contains, "{value} {target}");
        assert_eq!(eval(NotContains, value, target), not, "{value} {target}");
        assert_eq!(eval(Equals, value, target), Tri::False, "{value} {target}");
    }
}

#[test]
fn a_hit_in_the_text_decides_as_before() {
    let value = r#""branch":"main","force":true"#;
    for target in [
        r#"{"force":true,"branch":"main"}"#,
        r#"{"opts":{"branch":"main","force":true},"x":0}"#,
        r#"[{"branch":"main","force":true}]"#,
    ] {
        assert_eq!(eval(Contains, value, target), Tri::True, "{target}");
        assert_eq!(eval(NotContains, value, target), Tri::False, "{target}");
        assert_eq!(
            rules_match(Contains, value, target),
            [Match::Yes; 3],
            "{target}"
        );
    }
    // By text a value may end in the middle of a longer one.
    assert_eq!(
        eval(Contains, r#""a":1,"b":2"#, r#"{"a":1,"b":25}"#),
        Tri::True
    );
}

/// What does not read as members, or is not compared with an object or array, is compared as
/// text only.
#[test]
fn other_values_and_other_targets_are_compared_as_text() {
    let reordered = r#"{"Force":true,"G":0,"branch":"main"}"#;
    for value in [
        r#""Force":true,"branch":"ma"#,
        r#"orce":true,"branch":"main""#,
        r#""Force":true,"branch":"main","#,
        r#""Force":true,"Force":true"#,
        r#""Force":true,"force":true"#,
        r#"{"Force":true,"Force":true}"#,
        r#"[{"Force":true,"branch":"main"}]"#,
        "{}",
        r#""main","branch""#,
    ] {
        assert_eq!(eval(Equals, value, reordered), Tri::False, "{value}");
        assert_eq!(eval(Contains, value, reordered), Tri::False, "{value}");
    }
    for target in [
        r#""{\"Force\":true,\"G\":0,\"branch\":\"main\"}""#,
        "1",
        "null",
    ] {
        assert_eq!(eval(Contains, TWO, target), Tri::False, "{target}");
    }
    // Without a pointer the bytes themselves are matched.
    let mut raw = condition(Contains, TWO);
    raw.json_pointer = None;
    assert_eq!(raw.eval(&facts(reordered)), Tri::False);
}

#[test]
fn what_was_doubt_stays_doubt() {
    for target in [
        r#"{"force":true,"force":false,"branch":"main"}"#,
        r#"{"force":true,"Force":false,"branch":"main"}"#,
        r#"{"force":true,"branch":"main","n":1.0}"#,
    ] {
        for op in [Contains, NotContains, Equals] {
            assert_eq!(eval(op, TWO, target), Tri::Unknown, "{op:?} {target}");
        }
    }
    let mut cut = facts(r#"{"target":{"Force":false}}"#);
    cut.truncated = true;
    assert_eq!(condition(Contains, TWO).eval(&cut), Tri::Unknown);
}

/// What the save-time warning is shown for: several fields that are not whole members.
#[test]
fn a_value_that_names_fields_but_is_not_whole_members_is_told_apart() {
    for value in [
        r#""force":true,"branch":"ma"#,
        r#""force":true,"bran"#,
        r#"orce":true,"branch":"main""#,
        r#"true,"branch":"main""#,
        r#"{"force":true,"branch""#,
        r#""force":true,"branch":"main","#,
        r#""force":true},"x":{"a":1"#,
        r#""force":true,"force":false"#,
    ] {
        assert!(unreadable_fields(value), "{value}");
    }
    for value in [
        TWO,
        BRACED,
        r#""force":true"#,
        r#"{"force":true}"#,
        r#""tags":["a","b"]"#,
        r#""tags":["a","b""#,
        r#""note":"say \"a\":1, \"b\":2""#,
        r#"say \"a\":1,\"b\":2"#,
        r#""main","dev""#,
        r#""force":tr"#,
        "rm -rf, now: please",
        "force",
        "",
    ] {
        assert!(!unreadable_fields(value), "{value}");
    }
}

/// A large object is read once, however many members the value names.
#[test]
fn many_members_on_both_sides_are_read_in_linear_time() {
    let value = (0..100)
        .map(|i| format!(r#""k{i}":1"#))
        .collect::<Vec<_>>()
        .join(",");
    let target = (0..60_000)
        .rev()
        .map(|i| format!(r#""k{i}":1"#))
        .collect::<Vec<_>>()
        .join(",");
    // Many objects within, each holding all but the last of what is named.
    let nearly = (0..99)
        .map(|i| format!(r#""k{i}":1"#))
        .collect::<Vec<_>>()
        .join(",");
    let nearly = vec![format!("{{{nearly}}}"); 600].join(",");
    let start = std::time::Instant::now();
    assert_eq!(
        eval(Contains, &value, &format!("{{{target}}}")),
        Tri::Unknown
    );
    assert_eq!(eval(Contains, &value, &format!("[{nearly}]")), Tri::False);
    // Far above what it takes in a debug build, so a loaded machine does not fail it; a
    // reading that grows with the square of the body would still pass this bound by far.
    assert!(start.elapsed().as_secs() < 120, "{:?}", start.elapsed());
}
