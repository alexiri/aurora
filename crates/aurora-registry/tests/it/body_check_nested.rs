//! (FIX-380) `body_check.nested_keys`: the keys a nested object (or every object of a nested
//! array) may carry. Jira's `update.comment` lists `add`, `edit` and `remove`; only `add` is let by.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use aurora_registry::manifest::BodyCheck;
use serde_json::json;

fn check() -> BodyCheck {
    serde_json::from_value(json!({
        "allow_keys": ["fields", "update", "properties"],
        "nested_keys": [{ "at": "/update/comment/*", "allow_keys": ["add"] }]
    }))
    .unwrap()
}

fn why(c: &BodyCheck, body: serde_json::Value) -> Option<String> {
    c.violation(body.to_string().as_bytes(), false)
}

#[test]
fn only_add_passes_inside_update_comment() {
    let c = check();
    for ok in [
        json!({ "fields": { "summary": "x" } }),
        json!({ "update": {} }),
        json!({ "update": { "labels": [{ "add": "a" }] } }),
        json!({ "update": { "comment": [] } }),
        json!({ "update": { "comment": [{ "add": { "body": "hi" } }] } }),
        json!({ "update": { "comment": [{ "add": { "body": "a" } }, { "add": { "body": "b" } }] } }),
    ] {
        assert_eq!(why(&c, ok.clone()), None, "{ok}");
    }
}

#[test]
fn edit_remove_set_and_other_spellings_are_refused() {
    let c = check();
    for bad in [
        json!({ "update": { "comment": [{ "edit": { "id": "1", "body": "x" } }] } }),
        json!({ "update": { "comment": [{ "remove": { "id": "1" } }] } }),
        json!({ "update": { "comment": [{ "set": [{ "body": "x" }] }] } }),
        json!({ "update": { "comment": [{ "add": { "body": "a" } }, { "remove": { "id": "1" } }] } }),
        json!({ "update": { "comment": [{ "add": { "body": "a" }, "edit": { "id": "1" } }] } }),
        // another case of the checked keys: Jira's parser reads them as the same
        json!({ "update": { "comment": [{ "Edit": { "id": "1" } }] } }),
        json!({ "update": { "comment": [{ "ADD": { "body": "a" } }] } }),
        json!({ "update": { "Comment": [{ "edit": { "id": "1" } }] } }),
        json!({ "Update": { "comment": [{ "edit": { "id": "1" } }] } }),
        json!({ "update": { "COMMENT": [{ "remove": { "id": "1" } }] } }),
        // the wrong shapes are no way round it
        json!({ "update": { "comment": { "edit": { "id": "1" } } } }),
        json!({ "update": { "comment": "edit" } }),
        json!({ "update": { "comment": [ "edit" ] } }),
        json!({ "update": [ { "comment": [{ "edit": {} }] } ] }),
        json!({ "update": "comment" }),
    ] {
        assert!(why(&c, bad.clone()).is_some(), "{bad}");
    }
}

#[test]
fn a_repeated_key_on_the_path_is_refused() {
    let c = check();
    let body = r#"{"update":{"comment":[{"add":{"body":"a"}}],"comment":[{"edit":{"id":"1"}}]}}"#;
    assert!(c.violation(body.as_bytes(), false).is_some());
}

#[test]
fn a_path_without_a_last_star_checks_the_object_there() {
    let c: BodyCheck = serde_json::from_value(json!({
        "nested_keys": [{ "at": "/visibility", "allow_keys": ["type", "value"] }]
    }))
    .unwrap();
    assert_eq!(
        why(
            &c,
            json!({ "visibility": { "type": "role", "value": "x" } })
        ),
        None
    );
    assert_eq!(why(&c, json!({ "body": "x" })), None);
    assert!(
        why(
            &c,
            json!({ "visibility": { "type": "role", "identifier": "x" } })
        )
        .is_some()
    );
    assert!(why(&c, json!({ "visibility": [] })).is_some());
}

#[test]
fn dropping_or_loosening_the_rule_is_looser() {
    let was = check();
    assert!(!was.looser_than(&was));
    let mut none = was.clone();
    none.nested_keys.clear();
    assert!(none.looser_than(&was), "dropped");
    let mut wider = was.clone();
    wider.nested_keys[0].allow_keys.push("edit".into());
    assert!(wider.looser_than(&was), "a key more");
    let mut moved = was.clone();
    moved.nested_keys[0].at = "/update/other/*".into();
    assert!(moved.looser_than(&was), "another path");
    let mut stricter = was.clone();
    stricter.nested_keys[0].allow_keys.clear();
    assert!(!stricter.looser_than(&was), "no key at all is stricter");
    // Refusing `update` whole keeps nothing to check.
    let mut no_update = was.clone();
    no_update.nested_keys.clear();
    no_update.allow_keys = vec!["fields".into()];
    assert!(!no_update.looser_than(&was));
}

#[test]
fn a_check_without_it_serializes_as_it_did() {
    let c: BodyCheck = serde_json::from_value(json!({ "allow_keys": ["a"] })).unwrap();
    assert!(!serde_json::to_string(&c).unwrap().contains("nested"));
    assert!(
        serde_json::to_string(&check())
            .unwrap()
            .contains("nested_keys")
    );
}

fn manifest(rule: &str) -> String {
    format!(
        r#"package: {{ id: demo-pkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: P }}
apps:
  - about: {{ id: demo, name: Demo }}
    connect:
      - id: open
        kind: fields
        fields: []
    hosts:
      - match: {{ host: demo.example.org }}
        inject: []
    tools:
      write:
        items:
          - {{ id: edit, name: Edit, host: demo.example.org, path: /x, methods: [PUT], body_check: {{ nested_keys: [ {rule} ] }} }}
    approvals:
      edit: {{ title: Edit, fields: [] }}
"#
    )
}

fn codes(rule: &str) -> Vec<&'static str> {
    match aurora_registry::Manifest::parse(&manifest(rule), "0.1.0") {
        Err(v) => v.iter().map(|x| x.code).collect(),
        Ok(m) => aurora_registry::validate::manifest(&m)
            .iter()
            .map(|x| x.code)
            .collect(),
    }
}

#[test]
fn the_linter_reads_the_path_and_the_keys() {
    let c = codes("{ at: /update/comment/*, allow_keys: [add] }");
    assert!(c.is_empty(), "{c:?}");
    let c = codes("{ at: /visibility, allow_keys: [type, value] }");
    assert!(c.is_empty(), "{c:?}");
    for bad in [
        "{ at: update/comment/*, allow_keys: [add] }",
        "{ at: /*, allow_keys: [add] }",
        "{ at: /update//comment, allow_keys: [add] }",
        "{ at: /update/*/comment, allow_keys: [add] }",
        "{ at: /update/comment/*, allow_keys: ['a b'] }",
        "{ at: /update/comment/*, allow_keys: [] }",
        "{ at: '/update/comment/*/', allow_keys: [add] }",
    ] {
        let c = codes(bad);
        // An empty list is a rule that refuses every element: allowed. The rest are not.
        if bad.contains("allow_keys: []") {
            assert!(c.is_empty(), "{bad}: {c:?}");
        } else {
            assert!(c.contains(&"body_check_nested_keys"), "{bad}: {c:?}");
        }
    }
}
