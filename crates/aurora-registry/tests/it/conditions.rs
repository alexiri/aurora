//! (FIX-380, C-1281) A tool's `conditions`: every refusal of the linter, the snapshot's hash of a
//! package without them, and the permission diff of removing or loosening one.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::BTreeSet;

use aurora_registry::diff::{Widening, widens};
use aurora_registry::{Manifest, Violation, validate};

const CONDITION: &str = r#"    conditions:
      cancel_booking:
        lookups:
          booking:
            vars:
              id: { source: path, segment: 4, pattern: "^[0-9]{1,12}$" }
            get: "/rooms/api/bookings/{id}"
            take: { owner: /owner/key }
          me:
            get: "/rooms/api/me"
            take: { key: /key }
        require:
          - { equal: [booking.owner, me.key], refusal: "only your own bookings can be cancelled" }"#;

fn manifest(tail: &str) -> String {
    format!(
        r#"package: {{ id: rooms-pkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Rooms }}
apps:
  - about: {{ id: rooms, name: Rooms }}
    connect:
      - id: open
        kind: fields
        fields: []
    hosts:
      - match: {{ host: rooms.example.org }}
        inject: []
    tools:
      read:
        items:
          - {{ id: get_booking, name: Get a booking, host: rooms.example.org, path: /rooms/api/bookings/*, methods: [GET] }}
          - {{ id: get_me, name: Who am I, host: rooms.example.org, path: /rooms/api/me, methods: [GET] }}
      write:
        items:
          - {{ id: cancel_booking, name: Cancel, host: rooms.example.org, path: /rooms/api/bookings/*/cancel, methods: [POST] }}
          - {{ id: rename_booking, name: Rename, host: rooms.example.org, path: /rooms/api/bookings/*/rename, methods: [POST] }}
    approvals:
      cancel_booking:
        title: Cancel a booking
        fields:
          - {{ label: Id, source: path, segment: 4 }}
{tail}
"#
    )
}

fn good() -> String {
    manifest(CONDITION)
}

fn run(y: &str) -> Vec<Violation> {
    match Manifest::parse(y, "0.1.0") {
        Err(v) => v,
        Ok(m) => validate::manifest(&m),
    }
}

fn codes(y: &str) -> BTreeSet<&'static str> {
    run(y).iter().map(|v| v.code).collect()
}

fn with(from: &str, to: &str) -> String {
    let y = good();
    assert!(y.contains(from), "{from}");
    y.replacen(from, to, 1)
}

#[test]
fn a_well_formed_condition_is_valid() {
    let v = run(&good());
    assert!(v.is_empty(), "{v:#?}");
}

#[test]
fn a_condition_needs_no_variables() {
    // `me` above has none: allowed for conditions.
    let m = Manifest::parse(&good(), "0.1.0").unwrap();
    assert!(
        m.apps[0].conditions["cancel_booking"].lookups["me"]
            .vars
            .is_empty()
    );
}

#[test]
fn every_refusal() {
    let table: Vec<(String, &str)> = vec![
        // The tool
        (
            with(
                "      cancel_booking:\n        lookups",
                "      nope:\n        lookups",
            ),
            "condition_unknown_tool",
        ),
        (
            with(
                "      cancel_booking:\n        lookups",
                "      get_booking:\n        lookups",
            ),
            "condition_on_read_tool",
        ),
        // Lookups
        (
            with("get: \"/rooms/api/me\"", "get: \"https://evil.example/me\""),
            "condition_get_invalid",
        ),
        (
            with("get: \"/rooms/api/me\"", "get: \"/rooms/../me\""),
            "condition_get_invalid",
        ),
        (
            with(
                "get: \"/rooms/api/bookings/{id}\"",
                "get: \"/rooms/api/bookings/{nope}\"",
            ),
            "condition_get_invalid",
        ),
        (
            with(
                "get: \"/rooms/api/bookings/{id}\"",
                "get: \"/rooms/api/bookings\"",
            ),
            "condition_lookup_invalid",
        ),
        (
            with("pattern: \"^[0-9]{1,12}$\"", "pattern: \"^.{1,12}$\""),
            "condition_var_pattern_invalid",
        ),
        // A variable reads a path segment: never a header, the query or a body.
        (
            with(
                "id: { source: path, segment: 4, pattern: \"^[0-9]{1,12}$\" }",
                "id: { source: query, name: id, pattern: \"^[0-9]{1,12}$\" }",
            ),
            "condition_var_source",
        ),
        (
            with(
                "id: { source: path, segment: 4, pattern: \"^[0-9]{1,12}$\" }",
                "id: { source: header, name: x-id, pattern: \"^[0-9]{1,12}$\" }",
            ),
            "condition_var_source",
        ),
        (
            with(
                "id: { source: path, segment: 4, pattern: \"^[0-9]{1,12}$\" }",
                "id: { source: body, steps: [ { json: /id } ], pattern: \"^[0-9]{1,12}$\" }",
            ),
            "condition_var_source",
        ),
        (
            with(
                "id: { source: path, segment: 4, pattern: \"^[0-9]{1,12}$\" }",
                "id: { source: path, segment: 0, pattern: \"^[0-9]{1,12}$\" }",
            ),
            "condition_var_source",
        ),
        // A take no comparison uses; a comparison naming what is not there.
        (
            with("take: { key: /key }", "take: { key: /key, extra: /x }"),
            "condition_take_unused",
        ),
        (
            with(
                "equal: [booking.owner, me.key]",
                "equal: [booking.owner, me.nope]",
            ),
            "condition_equal_unknown",
        ),
        (
            with(
                "equal: [booking.owner, me.key]",
                "equal: [booking.owner, you.key]",
            ),
            "condition_equal_unknown",
        ),
        (
            with(
                "equal: [booking.owner, me.key]",
                "equal: [booking.owner, key]",
            ),
            "condition_equal_unknown",
        ),
        // The refusal: words, not empty, not long, one line.
        (
            with(
                "refusal: \"only your own bookings can be cancelled\"",
                "refusal: \"\"",
            ),
            "condition_refusal_invalid",
        ),
        (
            with(
                "refusal: \"only your own bookings can be cancelled\"",
                &format!("refusal: \"{}\"", "x".repeat(201)),
            ),
            "condition_refusal_invalid",
        ),
        (
            with(
                "refusal: \"only your own bookings can be cancelled\"",
                "refusal: \"two\\nlines\"",
            ),
            "condition_refusal_invalid",
        ),
        // Too many comparisons, and none.
        (
            with(
                "          - { equal: [booking.owner, me.key], refusal: \"only your own bookings can be cancelled\" }",
                &"          - { equal: [booking.owner, me.key], refusal: \"no\" }\n".repeat(5),
            ),
            "condition_require_invalid",
        ),
        (
            with(
                "        require:\n          - { equal: [booking.owner, me.key], refusal: \"only your own bookings can be cancelled\" }",
                "        require: []",
            ),
            "condition_require_invalid",
        ),
        // A `quoted` read is no condition's (`large_answer` is: see the next test).
        (
            with(
                "take: { owner: /owner/key }",
                "take: { owner: /owner/key }\n            quoted: [owner]",
            ),
            "condition_lookup_invalid",
        ),
        // A pointer with a `*`.
        (
            with("take: { owner: /owner/key }", "take: { owner: /*/key }"),
            "condition_take_invalid",
        ),
    ];
    for (y, want) in &table {
        let got = codes(y);
        assert!(got.contains(want), "expected {want}, got {got:?}\n{y}");
    }
}

#[test]
fn a_long_answer_may_be_declared() {
    let y = with(
        "take: { owner: /owner/key }",
        "take: { owner: /owner/key }\n            large_answer: true",
    );
    assert!(run(&y).is_empty(), "{:?}", run(&y));
}

#[test]
fn three_lookups_are_too_many() {
    let y = with(
        "          me:\n",
        "          other:\n            get: \"/rooms/api/other\"\n            take: { a: /a }\n          me:\n",
    );
    assert!(
        codes(&y).contains("condition_lookup_invalid"),
        "{:?}",
        run(&y)
    );
}

/// A package without conditions is hashed as it was: the key is absent from what it compiles to.
#[test]
fn no_conditions_means_no_key_in_the_snapshot() {
    let m = Manifest::parse(&manifest(""), "0.1.0").unwrap();
    let json = serde_json::to_string(&m.apps[0]).unwrap();
    assert!(!json.contains("conditions"), "{json}");
    let m = Manifest::parse(&good(), "0.1.0").unwrap();
    let json = serde_json::to_string(&m.apps[0]).unwrap();
    assert!(json.contains("conditions"), "{json}");
}

#[test]
fn an_older_reader_refuses_a_manifest_that_names_conditions() {
    // Stands for a core built before this key: `deny_unknown_fields` on the app.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Old {
        about: serde_json::Value,
        #[serde(default)]
        connect: Vec<serde_json::Value>,
        #[serde(default)]
        hosts: Vec<serde_json::Value>,
        tools: serde_json::Value,
        #[serde(default)]
        approvals: serde_json::Value,
    }
    let m = Manifest::parse(&good(), "0.1.0").unwrap();
    let v = serde_json::to_value(&m.apps[0]).unwrap();
    assert!(serde_json::from_value::<Old>(v).is_err());
}

fn parsed(y: &str) -> Manifest {
    Manifest::parse(y, "0.1.0").unwrap()
}

fn conditions(old: &Manifest, new: &Manifest) -> Vec<Widening> {
    widens(old, new)
        .into_iter()
        .filter(|w| matches!(w, Widening::Condition { .. }))
        .collect()
}

fn lookups(old: &Manifest, new: &Manifest) -> usize {
    widens(old, new)
        .iter()
        .filter(|w| matches!(w, Widening::Lookup { .. }))
        .count()
}

#[test]
fn adding_a_condition_narrows_but_its_reads_are_listed() {
    let none = parsed(&manifest(""));
    let with = parsed(&good());
    assert!(conditions(&none, &with).is_empty());
    // `booking` and `me`, as for a card's reads.
    assert_eq!(lookups(&none, &with), 2);
    // Identical: nothing at all.
    assert!(widens(&with, &with).is_empty());
}

#[test]
fn removing_a_condition_widens() {
    let none = parsed(&manifest(""));
    let with = parsed(&good());
    let w = conditions(&with, &none);
    assert!(
        matches!(&w[..], [Widening::Condition { tool, what, .. }]
            if tool == "cancel_booking" && what.contains("removed")),
        "{w:?}"
    );
}

#[test]
fn dropping_a_comparison_widens() {
    let two = parsed(&with(
        "refusal: \"only your own bookings can be cancelled\" }",
        "refusal: \"only your own bookings can be cancelled\" }\n          - { equal: [booking.owner, me.key], refusal: \"again\" }",
    ));
    let one = parsed(&good());
    assert!(
        conditions(&two, &one).is_empty(),
        "the same comparison stays"
    );
    // A different comparison is not the old one.
    let other = parsed(&with(
        "equal: [booking.owner, me.key]",
        "equal: [me.key, booking.owner]",
    ));
    let w = conditions(&one, &other);
    assert_eq!(w.len(), 1, "{w:?}");
}

#[test]
fn another_read_for_a_comparison_widens() {
    let one = parsed(&good());
    for (from, to) in [
        (
            "take: { owner: /owner/key }",
            "take: { owner: /owner/name }",
        ),
        ("get: \"/rooms/api/me\"", "get: \"/rooms/api/other\""),
        ("^[0-9]{1,12}$", "^[0-9]{1,13}$"),
    ] {
        let changed = parsed(&with(from, to));
        let w = conditions(&one, &changed);
        assert_eq!(w.len(), 1, "{from}: {w:?}");
        assert!(lookups(&one, &changed) >= 1, "{from}");
    }
}

#[test]
fn a_stricter_condition_and_a_new_refusal_words_widen_nothing() {
    let one = parsed(&good());
    // Other words of refusal are no change of what is refused.
    let words = parsed(&with(
        "only your own bookings can be cancelled",
        "not yours",
    ));
    assert!(
        widens(&one, &words).is_empty(),
        "{:?}",
        widens(&one, &words)
    );
    // A second comparison narrows.
    let two = parsed(&with(
        "refusal: \"only your own bookings can be cancelled\" }",
        "refusal: \"only your own bookings can be cancelled\" }\n          - { equal: [booking.owner, booking.owner], refusal: \"x\" }",
    ));
    assert!(conditions(&one, &two).is_empty());
}

#[test]
fn a_tool_that_is_gone_takes_its_condition_with_it() {
    let one = parsed(&good());
    let gone = parsed(
        &manifest("")
            .replace(
                "          - { id: cancel_booking, name: Cancel, host: rooms.example.org, path: /rooms/api/bookings/*/cancel, methods: [POST] }\n",
                "",
            )
            .replace(
                "    approvals:\n      cancel_booking:\n        title: Cancel a booking\n        fields:\n          - { label: Id, source: path, segment: 4 }\n",
                "",
            ),
    );
    assert!(conditions(&one, &gone).is_empty());
}
