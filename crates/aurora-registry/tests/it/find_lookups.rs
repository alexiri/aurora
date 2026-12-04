//! (P6-CARD-3) An approval entry's context `hints` and `find` lookups: every refusal of the
//! linter, the permission diff, and the one Aurora header an operation may name.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::BTreeSet;

use aurora_registry::diff::widens;
use aurora_registry::{Manifest, Violation, validate};

const GOOD: &str = r#"package: { id: boxes-pkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Boxes }
apps:
  - about: { id: boxes, name: Boxes }
    connect:
      - id: open
        kind: fields
        fields: []
    hosts:
      - match: { host: boxes.example.org }
        inject: []
    tools:
      read:
        items:
          - { id: list_threads, name: List, host: boxes.example.org, path: /boxes/*/threads, methods: [GET] }
      write:
        items:
          - { id: apply, name: Apply, host: boxes.example.org, path: /apply, methods: [POST] }
    approvals:
      apply:
        title: Apply
        hints:
          box: { pattern: "^[0-9]{1,6}$", description: "the box" }
        lookups:
          item:
            get: "/boxes/{hint.box}/threads"
            find:
              each: "/*/items/*"
              by: /id
              wanted: { source: body, steps: [ { json: "/ids/*" } ], pattern: "^[0-9]{1,6}$" }
              require_true: [/open]
              pages: { param: page, size_param: per_page, size: 100 }
            take: { text: "/*/items/*/text" }
            quoted: [text]
        lookup_required: true
        fields:
          - { label: Text, source: lookup, lookup: item, take: text }
"#;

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
    assert!(GOOD.contains(from), "{from}");
    GOOD.replacen(from, to, 1)
}

#[test]
fn a_well_formed_find_is_valid() {
    assert!(run(GOOD).is_empty(), "{:#?}", run(GOOD));
}

#[test]
fn every_refusal() {
    let hint = "box: { pattern: \"^[0-9]{1,6}$\", description: \"the box\" }";
    let cases: Vec<(String, &str)> = vec![
        // hints
        (with("{hint.box}", "{hint.other}"), "lookup_get_unknown_var"),
        (with("{hint.box}", "{box}"), "lookup_get_unknown_var"),
        (
            with("/boxes/{hint.box}/threads", "/boxes/1/threads"),
            "lookup_hint_unused",
        ),
        (
            with(
                hint,
                "box: { pattern: \"^.{1,6}$\", description: \"the box\" }",
            ),
            "lookup_var_pattern_invalid",
        ),
        (
            with(
                hint,
                "box: { pattern: \"^[0-9]{1,6}$\", description: \"\" }",
            ),
            "lookup_hint_invalid",
        ),
        (
            with(
                hint,
                "box: { pattern: \"^[0-9]{1,6}$\", description: \"a\\nb\" }",
            ),
            "lookup_hint_invalid",
        ),
        (
            with(
                hint,
                &format!(
                    "box: {{ pattern: \"^[0-9]{{1,6}}$\", description: \"{}\" }}",
                    "x".repeat(121)
                ),
            ),
            "lookup_hint_invalid",
        ),
        // find
        (
            with("each: \"/*/items/*\"", "each: \"/*/items\""),
            "lookup_find_invalid",
        ),
        (with("by: /id", "by: \"/*/id\""), "lookup_find_invalid"),
        (
            with("require_true: [/open]", "require_true: [open]"),
            "lookup_find_invalid",
        ),
        (
            with("param: page,", "param: per_page,"),
            "lookup_find_invalid",
        ),
        (
            with("param: page,", "param: \"a&b\","),
            "lookup_find_invalid",
        ),
        (with("size: 100", "size: 101"), "lookup_find_invalid"),
        (with("size: 100", "size: 0"), "lookup_find_invalid"),
        (
            with("{hint.box}/threads", "{hint.box}/threads?page=1"),
            "lookup_find_invalid",
        ),
        (
            with("json: \"/ids/*\"", "json: \"/*/ids/*\""),
            "lookup_var_source",
        ),
        (
            with("json: \"/ids/*\"", "json: \"/ids/*/id\""),
            "lookup_var_source",
        ),
        (
            with(
                "wanted: { source: body, steps: [ { json: \"/ids/*\" } ],",
                "wanted: { source: path, segment: 0,",
            ),
            "lookup_var_source",
        ),
        (
            with(
                "wanted: { source: body, steps: [ { json: \"/ids/*\" } ],",
                "wanted: { source: header, name: X-Aurora-Context,",
            ),
            "lookup_var_source",
        ),
        (
            with(
                "pattern: \"^[0-9]{1,6}$\" }\n              require_true",
                "pattern: \"^[0-9/]{1,6}$\" }\n              require_true",
            ),
            "lookup_var_pattern_invalid",
        ),
        // takes
        (
            with(
                "take: { text: \"/*/items/*/text\" }",
                "take: { text: \"/text\" }",
            ),
            "lookup_take_invalid",
        ),
        (
            with(
                "take: { text: \"/*/items/*/text\" }",
                "take: { text: \"/*/other/*/text\" }",
            ),
            "lookup_take_invalid",
        ),
        (
            with("quoted: [text]", "quoted: [nope]"),
            "lookup_take_unknown",
        ),
    ];
    for (y, code) in cases {
        assert!(codes(&y).contains(code), "{code}: {:?}\n{y}", codes(&y));
    }
}

#[test]
fn a_find_field_counts_for_each_value_it_may_look_for() {
    let rows = |n: usize| {
        let mut y = GOOD.to_owned();
        for i in 0..n {
            y.push_str(&format!(
                "          - {{ label: T{i}, source: lookup, lookup: item, take: text }}\n"
            ));
        }
        codes(&y)
    };
    // 7 fields of the list are 28 rows; 8 would be 32.
    assert!(rows(6).is_empty(), "{:?}", rows(6));
    assert!(rows(7).contains("summary_too_many_fields"));
}

#[test]
fn a_new_or_changed_hint_pattern_or_find_widens_and_words_do_not() {
    let old = Manifest::parse(GOOD, "0.1.0").unwrap();
    for (from, to) in [(
        "description: \"the box\"",
        "description: \"the box it is in\"",
    )] {
        let new = Manifest::parse(&with(from, to), "0.1.0").unwrap();
        assert!(widens(&old, &new).is_empty(), "{from}");
    }
    for (from, to) in [
        (
            "box: { pattern: \"^[0-9]{1,6}$\"",
            "box: { pattern: \"^[a-z0-9]{1,6}$\"",
        ),
        ("require_true: [/open]", "require_true: []"),
        ("by: /id", "by: /other"),
        ("size: 100", "size: 50"),
        ("quoted: [text]", "quoted: []"),
        (
            "            quoted: [text]\n",
            "            quoted: [text]\n            large_answer: true\n",
        ),
    ] {
        let new = Manifest::parse(&with(from, to), "0.1.0").unwrap();
        assert_eq!(widens(&old, &new).len(), 1, "{from}");
    }
}
