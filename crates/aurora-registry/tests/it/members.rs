//! (FIX-374) The `members` card decoder: the linter's refusals, what an older gateway does with
//! it, and the permission diff of a card that gains it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use std::collections::BTreeSet;

use aurora_registry::{Manifest, Violation, validate};

const SUMMARY: &str =
    "          - { label: Summary, source: body, steps: [ { json: /fields/summary } ] }";
const PROJECT: &str =
    "          - { label: Project, source: body, steps: [ { json: /fields/project } ] }";
const OTHER: &str = "          - { label: Other fields, source: body, steps: [ { members: { at: /fields, except: [summary, project] } } ], whole: true }";

fn manifest(rows: &[&str]) -> String {
    format!(
        r#"package: {{ id: tracker-pkg, version: 1.0.0, contract: 1, min_core: 0.1.0, publisher: aurora, name: Tracker }}
apps:
  - about: {{ id: tracker, name: Tracker }}
    connect:
      - id: open
        kind: fields
        fields: []
    hosts:
      - match: {{ host: tracker.example.org }}
        inject: []
    tools:
      write:
        items:
          - {{ id: create_issue, name: Create, host: tracker.example.org, path: /api/issue, methods: [POST] }}
    approvals:
      create_issue:
        title: Create an issue
        fields:
{}
"#,
        rows.join("\n")
    )
}

fn good() -> String {
    manifest(&[PROJECT, SUMMARY, OTHER])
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

fn with_other(row: &str) -> String {
    manifest(&[PROJECT, SUMMARY, row])
}

#[test]
fn members_with_each_except_name_shown_by_a_row_is_valid() {
    let v = run(&good());
    assert!(v.is_empty(), "{v:#?}");
}

#[test]
fn members_without_whole_is_refused() {
    let row = OTHER.replace(", whole: true", "");
    assert_eq!(
        codes(&with_other(&row)),
        BTreeSet::from(["card_members_invalid"])
    );
    let row = OTHER.replace("whole: true", "whole: false");
    assert_eq!(
        codes(&with_other(&row)),
        BTreeSet::from(["card_members_invalid"])
    );
}

#[test]
fn members_needs_one_to_sixteen_plain_different_names() {
    let names16: Vec<String> = (0..16).map(|i| format!("n{i}")).collect();
    let rows = |except: &str| {
        with_other(&format!(
            "          - {{ label: Other fields, source: body, steps: [ {{ members: {{ at: /fields, except: [{except}] }} }} ], whole: true }}"
        ))
    };
    assert_eq!(codes(&rows("")), BTreeSet::from(["card_members_invalid"]));
    assert_eq!(
        codes(&rows("summary, summary, project")),
        BTreeSet::from(["card_members_invalid"])
    );
    assert_eq!(
        codes(&rows("summary, project, \"\"")),
        BTreeSet::from(["card_members_invalid"])
    );
    assert_eq!(
        codes(&rows("summary, project, \"a\\nb\"")),
        BTreeSet::from(["card_members_invalid"])
    );
    // 17 names is one too many (they are also unshown, which is reported too, but the count is).
    let seventeen = format!("summary, project, {}", names16.join(", "));
    assert!(codes(&rows(&seventeen)).contains("card_members_invalid"));
}

#[test]
fn members_reads_an_object_at_a_plain_pointer_and_is_the_only_step() {
    for at in ["fields", "/fields/*", "\"\""] {
        let row = OTHER.replace("at: /fields", &format!("at: {at}"));
        assert!(
            codes(&with_other(&row)).contains("card_members_invalid"),
            "{at}"
        );
    }
    let row = OTHER.replace(
        "steps: [ { members:",
        "steps: [ { json: /fields }, { members:",
    );
    assert!(codes(&with_other(&row)).contains("card_members_invalid"));
}

#[test]
fn a_name_left_off_must_have_a_row_of_its_own_on_the_same_card() {
    // `project` has no row.
    assert_eq!(
        codes(&manifest(&[SUMMARY, OTHER])),
        BTreeSet::from(["card_except_unshown"])
    );
    // A row of another member, a looser spelling, a row that is not a `json` read of it, or one
    // on another pointer does not count.
    for row in [
        "          - { label: Project, source: body, steps: [ { json: /fields/projects/key } ] }",
        "          - { label: Project, source: body, steps: [ { json: /fields/Project/key } ] }",
        "          - { label: Project, source: body, steps: [ { json: /project/key } ] }",
        "          - { label: Project, source: body, steps: [ { json: /fields/* } ] }",
        "          - { label: Project, source: body, steps: [ { json_count: /fields/project } ] }",
    ] {
        assert_eq!(
            codes(&manifest(&[row, SUMMARY, OTHER])),
            BTreeSet::from(["card_except_unshown"]),
            "{row}"
        );
    }
    // A row that reads only a part of the member (`/fields/project/key`) does not count: the
    // rest of it would be on no row.
    let part =
        "          - { label: Project, source: body, steps: [ { json: /fields/project/key } ] }";
    assert_eq!(
        codes(&manifest(&[part, SUMMARY, OTHER])),
        BTreeSet::from(["card_except_unshown"])
    );
    let part_text = "          - { label: Project, source: body, steps: [ { json_text: /fields/project/name } ] }";
    assert_eq!(
        codes(&manifest(&[part_text, SUMMARY, OTHER])),
        BTreeSet::from(["card_except_unshown"])
    );
    // The member's own row.
    assert!(run(&manifest(&[PROJECT, SUMMARY, OTHER])).is_empty());
    // A row that is on the card of some requests only does not count for a field on all of them
    // (`at`), and one with the same `at` does.
    let tail = PROJECT.replace("steps:", "at: issue, steps:");
    assert_eq!(
        codes(&manifest(&[&tail, SUMMARY, OTHER])),
        BTreeSet::from(["card_except_unshown"])
    );
    let same = OTHER.replace("steps:", "at: issue, steps:");
    assert!(run(&manifest(&[&tail, SUMMARY, &same])).is_empty());
    // A name with a slash or a tilde is written as a pointer says it.
    let row = "          - { label: Odd, source: body, steps: [ { json: /fields/a~1b~0c } ] }";
    let other = OTHER.replace("[summary, project]", "[summary, project, \"a/b~c\"]");
    let y = manifest(&[PROJECT, SUMMARY, row, &other]);
    assert!(run(&y).is_empty(), "{:#?}", run(&y));
}

/// A gateway built before `members` refuses the package: its decoder list does not know the key,
/// so the snapshot cannot be read and the card is never shown without the row.
#[test]
fn an_older_gateway_refuses_a_snapshot_with_members() {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    #[allow(dead_code)]
    enum Old {
        Json(String),
        Names(String),
    }
    let m = Manifest::parse(&good(), "0.1.0").unwrap();
    let card = serde_json::to_value(&m.apps[0].approvals["create_issue"]).unwrap();
    let steps = &card["fields"][2]["steps"][0];
    assert!(steps.get("members").is_some(), "{steps}");
    assert!(serde_json::from_value::<Old>(steps.clone()).is_err());
    // The current reader reads it back as it was.
    let again: aurora_registry::manifest::Approval = serde_json::from_value(card).unwrap();
    assert_eq!(again.fields.len(), 3);
    // And an unknown decoder is a parse refusal, not a row left off.
    let unknown = good().replace("members:", "membres:");
    assert!(Manifest::parse(&unknown, "0.1.0").is_err());
}
