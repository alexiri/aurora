//! (D-530) A condition on a body reads a matched object or array as text. That text must not
//! depend on the order the sender wrote the object's members in: otherwise moving one member would
//! slip past a block rule, or satisfy an allow rule.
#![allow(clippy::unwrap_used)]

use aurora_policy::rule::{Condition, ConditionOn, ConditionOp, Tri};
use aurora_policy::{RequestFacts, RequestIdentity};

fn eval(op: ConditionOp, value: &str, body: &str) -> Tri {
    let mut facts: RequestFacts = serde_json::from_value(serde_json::json!({
        "host": "api.example.com", "port": 443, "path": "/x", "method": "POST",
        "identity": serde_json::to_value(RequestIdentity::default()).unwrap(),
    }))
    .unwrap();
    facts.body_prefix = body.as_bytes().to_vec();
    Condition {
        on: ConditionOn::Body,
        op,
        value: value.to_owned(),
        json_pointer: Some("/target".to_owned()),
    }
    .eval(&facts)
}

/// The same object, its members written both ways round, at both depths.
const BODIES: [&str; 3] = [
    r#"{"target":{"branch":"main","force":true,"opts":{"a":1,"b":[{"x":1,"y":2}]}}}"#,
    r#"{"target":{"force":true,"branch":"main","opts":{"a":1,"b":[{"x":1,"y":2}]}}}"#,
    r#"{"target":{"opts":{"b":[{"y":2,"x":1}],"a":1},"force":true,"branch":"main"}}"#,
];

#[test]
fn a_condition_on_an_object_reads_the_same_however_its_members_are_ordered() {
    // The text a rule is written against: compact, the keys sorted.
    let sorted = r#"{"branch":"main","force":true,"opts":{"a":1,"b":[{"x":1,"y":2}]}}"#;
    for body in BODIES {
        assert_eq!(eval(ConditionOp::Equals, sorted, body), Tri::True, "{body}");
        for part in [r#""branch":"main","force":true"#, r#"{"x":1,"y":2}"#] {
            assert_eq!(eval(ConditionOp::Contains, part, body), Tri::True, "{body}");
            assert_eq!(
                eval(ConditionOp::NotContains, part, body),
                Tri::False,
                "{body}"
            );
        }
    }
}
